//! A project's memory: indexing its code, notes, and answering queries within a budget.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crimson_api::Client;

use crate::extract::{self, Lang};
use crate::store::{Batch, Edge, Kind, Node, Rel, Store, id_of, terms};

/// Where embeddings come from.
#[derive(Clone)]
pub struct Embedder {
    pub client: Client,
    pub model: String,
}

impl Embedder {
    /// The node's embedding model: the configured one, else the first served model whose id looks
    /// like an embedding model and answers an embedding request.
    pub async fn find(client: &Client, configured: Option<&str>) -> Option<Embedder> {
        if let Some(m) = configured {
            return Some(Embedder { client: client.clone(), model: m.to_string() });
        }
        let models = client.models().await.ok()?;
        let looks = |id: &str| {
            let id = id.to_lowercase();
            ["embed", "bge", "e5-", "gte", "minilm", "nomic"].iter().any(|k| id.contains(k))
        };
        for m in models.iter().filter(|m| looks(&m.id)) {
            if client.embeddings(&m.id, &["probe".to_string()]).await.is_ok() {
                return Some(Embedder { client: client.clone(), model: m.id.clone() });
            }
        }
        None
    }

    pub async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let mut out = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(32) {
            out.extend(self.client.embeddings(&self.model, chunk).await.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }
}

/// The kinds of notes.
pub const NOTE_KINDS: &[&str] = &["user", "feedback", "project", "reference"];

pub struct Memory {
    pub root: PathBuf,
    pub project: Store,
    /// Notes about the user that apply in every project.
    pub global: Option<Store>,
    pub embedder: Option<Embedder>,
}

#[derive(Debug, Default, PartialEq)]
pub struct IndexReport {
    pub files_changed: usize,
    pub files_removed: usize,
    pub symbols: usize,
    pub embedded: usize,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').chars().take(60).collect()
}

/// The text embedded for a node.
fn embed_text(n: &Node) -> String {
    match n.kind {
        Kind::Note => format!("{}\n{}", n.label, n.text),
        Kind::File => format!("file {}: {}", n.file, n.text),
        k => format!("{} {} in {}: {}", k.word(), n.label, n.file, n.text),
    }
}

impl Memory {
    /// Opens (or creates) the stores: the project's in `project_dir`, the user's in `global_dir`.
    pub fn open(root: &Path, project_dir: &Path, global_dir: Option<&Path>) -> std::io::Result<Memory> {
        Ok(Memory {
            root: root.to_path_buf(),
            project: Store::open(project_dir)?,
            global: global_dir.map(Store::open).transpose()?,
            embedder: None,
        })
    }

    /// Uses `e` for embeddings; vectors made by another model are dropped (and remade by `index`).
    pub fn set_embedder(&mut self, e: Option<Embedder>) -> std::io::Result<()> {
        if let Some(e) = &e {
            for s in std::iter::once(&mut self.project).chain(self.global.as_mut()) {
                if s.manifest.embedding_model.as_deref() != Some(&e.model) {
                    s.drop_vectors(Some(e.model.clone()))?;
                }
            }
        }
        self.embedder = e;
        Ok(())
    }

    /// The project's source files, with modification time and size.
    fn scan(&self) -> HashMap<String, (u64, u64)> {
        let mut out = HashMap::new();
        let walker = ignore::WalkBuilder::new(&self.root)
            .hidden(true)
            .filter_entry(|e| !matches!(e.file_name().to_str(), Some("node_modules" | "target" | ".git" | ".crimson")))
            .build();
        for e in walker.flatten() {
            let p = e.path();
            if Lang::of(p).is_none() || !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let mtime =
                meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            if let Ok(rel) = p.strip_prefix(&self.root) {
                out.insert(rel.to_string_lossy().replace('\\', "/"), (mtime, meta.len()));
            }
            if out.len() >= 50_000 {
                break;
            }
        }
        out
    }

    /// Brings the code graph up to date with the files (only changed ones are read), then embeds
    /// whatever has no vector yet.
    pub async fn index(&mut self) -> Result<IndexReport, String> {
        let mut r = self.index_code()?;
        r.embedded = self.embed_missing().await?;
        Ok(r)
    }

    /// The code graph only (no embeddings): fast, local.
    pub fn index_code(&mut self) -> Result<IndexReport, String> {
        let now_files = self.scan();
        let old_files = self.project.manifest.files.clone();
        let changed: Vec<&String> =
            now_files.iter().filter(|(k, v)| old_files.get(*k) != Some(v)).map(|(k, _)| k).collect();
        let removed: Vec<&String> = old_files.keys().filter(|k| !now_files.contains_key(*k)).collect();
        let mut report =
            IndexReport { files_changed: changed.len(), files_removed: removed.len(), ..Default::default() };

        // Symbol names across the project, for resolving calls and uses (current store plus this batch).
        let mut by_name: HashMap<String, Vec<u64>> = HashMap::new();
        for n in self.project.all() {
            if !matches!(n.kind, Kind::File | Kind::Note) {
                let short = n.label.rsplit('.').next().unwrap_or(&n.label).to_string();
                by_name.entry(short).or_default().push(n.id);
            }
        }
        let mut batch = Batch::default();
        let t = now();
        let mut pending_refs: Vec<(u64, String, bool)> = Vec::new();
        for rel in changed.iter().copied().chain(removed.iter().copied()) {
            // What the file defined before: its Defines edges.
            let file_id = id_of(&format!("file:{rel}"));
            let before: HashSet<u64> =
                self.project.edges(file_id).into_iter().filter(|e| e.rel == Rel::Defines).map(|e| e.to).collect();
            let mut after = HashSet::new();
            if now_files.contains_key(rel) {
                let path = self.root.join(rel);
                let Some(lang) = Lang::of(&path) else { continue };
                let source = std::fs::read_to_string(&path).unwrap_or_default();
                let facts = extract::extract(lang, &source);
                batch.nodes.push(Node {
                    id: file_id,
                    kind: Kind::File,
                    label: rel.clone(),
                    file: rel.clone(),
                    line: 1,
                    text: facts.doc.clone(),
                    updated: t,
                });
                let mut keys = HashSet::new();
                let mut spans: Vec<(u32, u32, u64)> = Vec::new();
                for s in &facts.symbols {
                    let mut key = format!("sym:{rel}#{}", s.qualified);
                    if !keys.insert(key.clone()) {
                        key = format!("{key}@{}", s.line);
                    }
                    let id = id_of(&key);
                    after.insert(id);
                    spans.push((s.line, s.end_line, id));
                    batch.nodes.push(Node {
                        id,
                        kind: s.kind,
                        label: s.qualified.clone(),
                        file: rel.clone(),
                        line: s.line,
                        text: s.doc.clone(),
                        updated: t,
                    });
                    batch.edges.push(Edge { from: file_id, to: id, rel: Rel::Defines, confidence: 100 });
                    if let Some((owner, _)) = s.qualified.rsplit_once('.') {
                        let owner_id = id_of(&format!("sym:{rel}#{owner}"));
                        batch.edges.push(Edge { from: owner_id, to: id, rel: Rel::Defines, confidence: 100 });
                    }
                    by_name.entry(s.name.clone()).or_default().push(id);
                    report.symbols += 1;
                }
                // A reference belongs to the innermost symbol around it (else to the file).
                for r in &facts.references {
                    let from = spans
                        .iter()
                        .filter(|(a, b, _)| *a <= r.line && r.line <= *b)
                        .min_by_key(|(a, b, _)| b - a)
                        .map(|(_, _, id)| *id)
                        .unwrap_or(file_id);
                    pending_refs.push((from, r.name.clone(), r.call));
                }
            }
            batch.delete.extend(before.difference(&after).copied());
            if !now_files.contains_key(rel) {
                batch.delete.push(file_id);
            }
        }
        for (from, name, call) in pending_refs {
            let Some(targets) = by_name.get(&name) else { continue };
            let mut targets: Vec<u64> = targets.iter().copied().filter(|t| *t != from).collect();
            targets.sort();
            targets.dedup();
            if targets.is_empty() || targets.len() > 3 {
                continue;
            }
            let confidence = if targets.len() == 1 { 70 } else { 35 };
            let rel = if call { Rel::Calls } else { Rel::Uses };
            for to in targets {
                batch.edges.push(Edge { from, to, rel, confidence });
            }
        }
        // Edges from a file's symbols that were not rewritten would be lost with the new version of
        // their source node; every node in the batch carries all its outgoing edges above.
        self.project.write(batch).map_err(|e| format!("writing memory: {e}"))?;
        self.project.set_files(now_files).map_err(|e| format!("writing memory: {e}"))?;
        Ok(report)
    }

    /// Embeds every node without a vector (in both stores).
    pub async fn embed_missing(&mut self) -> Result<usize, String> {
        let mut total = 0;
        loop {
            let n = self.embed_some(256).await?;
            if n == 0 {
                return Ok(total);
            }
            total += n;
        }
    }

    /// Embeds up to `max` nodes that have no vector yet; returns how many (0: none left).
    pub async fn embed_some(&mut self, max: usize) -> Result<usize, String> {
        let Some(e) = self.embedder.clone() else { return Ok(0) };
        let mut total = 0;
        for s in std::iter::once(&mut self.project).chain(self.global.as_mut()) {
            let have = s.embedded();
            let todo: Vec<Node> = s.all().into_iter().filter(|n| !have.contains(&n.id)).take(max - total).collect();
            for chunk in todo.chunks(256) {
                let texts: Vec<String> = chunk.iter().map(embed_text).collect();
                let vecs = e.embed(&texts).await?;
                let vectors = chunk.iter().map(|n| n.id).zip(vecs).collect();
                s.write(Batch { vectors, ..Default::default() }).map_err(|e| format!("writing memory: {e}"))?;
                total += chunk.len();
            }
            if total >= max {
                break;
            }
        }
        Ok(total)
    }

    /// Up to `max` nodes that have no vector yet, as (in the global store, id, text to embed), for
    /// embedding without holding the memory: see [`Memory::store_vectors`].
    pub fn pending_embeddings(&self, max: usize) -> Vec<(bool, u64, String)> {
        let mut out = Vec::new();
        for (global, s) in [(false, Some(&self.project)), (true, self.global.as_ref())] {
            let Some(s) = s else { continue };
            let have = s.embedded();
            out.extend(
                s.all()
                    .into_iter()
                    .filter(|n| !have.contains(&n.id))
                    .take(max - out.len())
                    .map(|n| (global, n.id, embed_text(&n))),
            );
            if out.len() >= max {
                break;
            }
        }
        out
    }

    /// Stores vectors made for [`Memory::pending_embeddings`]; ones for nodes gone since are dropped.
    pub fn store_vectors(&mut self, global: bool, vectors: Vec<(u64, Vec<f32>)>) -> Result<(), String> {
        let store = if global { self.global.as_mut().ok_or("no global store")? } else { &mut self.project };
        let vectors: Vec<(u64, Vec<f32>)> = vectors.into_iter().filter(|(id, _)| store.get(*id).is_some()).collect();
        if vectors.is_empty() {
            return Ok(());
        }
        store.write(Batch { vectors, ..Default::default() }).map_err(|e| format!("writing memory: {e}"))
    }

    /// Writes or replaces a note. `about` names files or symbols it concerns.
    pub async fn write_note(
        &mut self,
        kind: &str,
        title: &str,
        body: &str,
        about: &[String],
    ) -> Result<String, String> {
        if !NOTE_KINDS.contains(&kind) {
            return Err(format!("the kind must be one of {}", NOTE_KINDS.join(", ")));
        }
        if title.trim().is_empty() || body.trim().is_empty() {
            return Err("a note needs a title and a body".into());
        }
        let key = format!("note:{}", slug(title));
        let node = Node {
            id: id_of(&key),
            kind: Kind::Note,
            label: title.trim().to_string(),
            file: String::new(),
            line: 0,
            text: format!("[{kind}] {}", body.trim()),
            updated: now(),
        };
        let mut edges = Vec::new();
        let mut linked = Vec::new();
        for a in about {
            let a = a.trim();
            let file_id = id_of(&format!("file:{a}"));
            if self.project.get(file_id).is_some() {
                edges.push(Edge { from: node.id, to: file_id, rel: Rel::About, confidence: 100 });
                linked.push(a.to_string());
                continue;
            }
            if let Some(n) = self.project.all().into_iter().find(|n| n.kind != Kind::Note && n.label == a) {
                edges.push(Edge { from: node.id, to: n.id, rel: Rel::About, confidence: 100 });
                linked.push(a.to_string());
            }
        }
        let vectors = match &self.embedder {
            Some(e) => e.embed(&[embed_text(&node)]).await.map(|v| vec![(node.id, v[0].clone())]).unwrap_or_default(),
            None => Vec::new(),
        };
        // Notes about the user go to the global store when there is one.
        let store = match (kind, self.global.as_mut()) {
            ("user", Some(g)) => g,
            _ => &mut self.project,
        };
        let id = node.id;
        store.write(Batch { nodes: vec![node], edges, vectors, delete: Vec::new() }).map_err(|e| e.to_string())?;
        let _ = id;
        Ok(if linked.is_empty() {
            format!("Saved the note \"{}\".", title.trim())
        } else {
            format!("Saved the note \"{}\", linked to {}.", title.trim(), linked.join(", "))
        })
    }

    /// Deletes a note by its title.
    pub fn forget(&mut self, title: &str) -> Result<bool, String> {
        let id = id_of(&format!("note:{}", slug(title)));
        for s in std::iter::once(&mut self.project).chain(self.global.as_mut()) {
            if s.get(id).is_some() {
                s.write(Batch { delete: vec![id], ..Default::default() }).map_err(|e| e.to_string())?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Scores nodes for a question: words and identifiers, plus embedding similarity.
    async fn seeds(&self, question: &str, only_notes: bool) -> Vec<(u64, f32, bool)> {
        let qv = match &self.embedder {
            Some(e) => e.embed(&[question.to_string()]).await.ok().and_then(|mut v| v.pop()),
            None => None,
        };
        let q_terms = terms(question);
        let mut scores: HashMap<(u64, bool), f32> = HashMap::new();
        for (global, store) in [(false, Some(&self.project)), (true, self.global.as_ref())] {
            let Some(store) = store else { continue };
            let lex = store.lexical(&q_terms);
            let top = lex.first().map(|x| x.1).unwrap_or(1.0).max(1e-6);
            for (id, s) in lex.into_iter().take(40) {
                *scores.entry((id, global)).or_default() += 0.5 * s / top;
            }
            if let Some(v) = &qv {
                for (id, s) in store.nearest(v, 40) {
                    *scores.entry((id, global)).or_default() += s.max(0.0);
                }
            }
        }
        let mut v: Vec<(u64, f32, bool)> = scores
            .into_iter()
            .filter_map(|((id, g), s)| {
                let store = if g { self.global.as_ref()? } else { &self.project };
                let n = store.get(id)?;
                if only_notes && n.kind != Kind::Note {
                    return None;
                }
                let boost = if n.kind == Kind::Note { 1.15 } else { 1.0 };
                Some((id, s * boost, g))
            })
            .collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        v
    }

    fn node_line(&self, n: &Node) -> String {
        match n.kind {
            Kind::Note => {
                let stale = self
                    .project
                    .edges(n.id)
                    .iter()
                    .filter_map(|e| self.project.get(e.to))
                    .any(|t| t.updated > n.updated);
                format!(
                    "NOTE {} — {}{}",
                    n.label,
                    n.text,
                    if stale { " (the code it is about changed since: check it)" } else { "" }
                )
            }
            Kind::File => {
                format!("FILE {}{}", n.file, if n.text.is_empty() { String::new() } else { format!(" — {}", n.text) })
            }
            k => format!(
                "{} {} [{}:{}]{}",
                k.word().to_uppercase(),
                n.label,
                n.file,
                n.line,
                if n.text.is_empty() { String::new() } else { format!(" — {}", n.text) }
            ),
        }
    }

    /// Answers a question from memory in at most about `budget` tokens: the best-matching nodes,
    /// then what they connect to.
    pub async fn query(&self, question: &str, budget: usize) -> String {
        let max_chars = budget.max(100) * 7 / 2;
        let seeds = self.seeds(question, false).await;
        if seeds.is_empty() {
            return "Nothing in memory matches. Search the code with grep and glob.".into();
        }
        let mut out: Vec<String> = Vec::new();
        let mut used = 0;
        let mut shown: HashSet<u64> = HashSet::new();
        let push = |line: String, out: &mut Vec<String>, used: &mut usize| -> bool {
            if *used + line.len() + 1 > max_chars {
                return false;
            }
            *used += line.len() + 1;
            out.push(line);
            true
        };
        let get = |id: u64, global: bool| {
            if global { self.global.as_ref().and_then(|g| g.get(id)) } else { self.project.get(id) }
        };
        // The best matches first.
        let top: Vec<(u64, f32, bool)> = seeds.into_iter().take(8).collect();
        for (id, _, g) in &top {
            if let Some(n) = get(*id, *g)
                && shown.insert(*id)
                && !push(self.node_line(&n), &mut out, &mut used)
            {
                break;
            }
        }
        // Then their neighbours, most certain first.
        'outer: for (id, _, g) in &top {
            if *g {
                continue;
            }
            let mut edges: Vec<(Edge, bool)> = self.project.edges(*id).into_iter().map(|e| (e, true)).collect();
            edges.extend(self.project.incoming(*id).into_iter().map(|e| (e, false)));
            edges.sort_by_key(|(e, _)| std::cmp::Reverse(e.confidence));
            for (e, outgoing) in edges.into_iter().take(6) {
                let other = if outgoing { e.to } else { e.from };
                let (Some(a), Some(b)) = (self.project.get(e.from), self.project.get(e.to)) else { continue };
                let line = format!("EDGE {} -{}-> {}", a.label, e.rel.word(), b.label);
                if !push(line, &mut out, &mut used) {
                    break 'outer;
                }
                if shown.insert(other)
                    && let Some(n) = self.project.get(other)
                    && !push(self.node_line(&n), &mut out, &mut used)
                {
                    break 'outer;
                }
            }
        }
        out.join("\n")
    }

    /// The notes most relevant to a prompt, for the start of a turn (empty if none fit well).
    pub async fn recall(&self, prompt: &str, budget: usize) -> String {
        let max_chars = budget * 7 / 2;
        let mut out = Vec::new();
        let mut used = 0;
        for (id, score, g) in self.seeds(prompt, true).await.into_iter().take(5) {
            if score < 0.45 {
                break;
            }
            let store = if g { self.global.as_ref() } else { Some(&self.project) };
            let Some(n) = store.and_then(|s| s.get(id)) else { continue };
            let line = format!("- {}: {}", n.label, n.text);
            if used + line.len() > max_chars {
                break;
            }
            used += line.len();
            out.push(line);
        }
        out.join("\n")
    }

    /// Every note (for `/memory`).
    pub fn notes(&self) -> Vec<Node> {
        let mut v: Vec<Node> = std::iter::once(&self.project)
            .chain(self.global.as_ref())
            .flat_map(|s| s.all())
            .filter(|n| n.kind == Kind::Note)
            .collect();
        v.sort_by_key(|n| std::cmp::Reverse(n.updated));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("crimson-memory-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let root = d.join("proj");
        std::fs::create_dir_all(root.join("shop")).unwrap();
        std::fs::write(
            root.join("shop/orders.py"),
            "\"\"\"Orders.\"\"\"\nfrom shop.prices import price_of\n\n\ndef get_total(items):\n    \"\"\"The order's total price.\"\"\"\n    return sum(price_of(s) * q for s, q in items)\n",
        )
        .unwrap();
        std::fs::write(root.join("shop/prices.py"), "PRICES = {}\n\n\ndef price_of(sku):\n    return PRICES[sku]\n")
            .unwrap();
        (root, d.join("mem"))
    }

    #[tokio::test]
    async fn indexes_queries_and_follows_changes() {
        let (root, mem) = project("index");
        let mut m = Memory::open(&root, &mem, None).unwrap();
        let r = m.index().await.unwrap();
        assert_eq!((r.files_changed, r.symbols), (2, 2));
        let a = m.query("how is the order total computed", 300).await;
        assert!(a.contains("FUNCTION get_total [shop/orders.py:5] — The order's total price."), "{a}");
        assert!(a.contains("EDGE get_total -calls-> price_of"), "{a}");

        // Unchanged files are not read again; a rename replaces the symbol.
        assert_eq!(m.index().await.unwrap().files_changed, 0);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let p = root.join("shop/orders.py");
        std::fs::write(&p, std::fs::read_to_string(&p).unwrap().replace("get_total", "order_total")).unwrap();
        let r = m.index().await.unwrap();
        assert_eq!(r.files_changed, 1);
        let all: Vec<String> = m.project.all().into_iter().map(|n| n.label).collect();
        assert!(all.contains(&"order_total".to_string()) && !all.contains(&"get_total".to_string()), "{all:?}");
        let a = m.query("order_total", 200).await;
        assert!(a.contains("EDGE order_total -calls-> price_of"), "{a}");

        // Embedding outside the lock: take what is pending, store vectors, and it is no longer pending.
        let pending = m.pending_embeddings(100);
        assert_eq!(pending.len(), m.project.len());
        let vectors = pending.iter().map(|p| (p.1, vec![1.0, 0.0, 0.5])).collect();
        m.store_vectors(false, vectors).unwrap();
        assert!(m.pending_embeddings(100).is_empty());

        // A removed file takes its symbols with it.
        std::fs::remove_file(root.join("shop/prices.py")).unwrap();
        m.index().await.unwrap();
        assert!(!m.project.all().iter().any(|n| n.label == "price_of"));
    }

    #[tokio::test]
    async fn notes_are_recalled_and_linked() {
        let (root, mem) = project("notes");
        let mut m = Memory::open(&root, &mem, Some(&mem.with_extension("global"))).unwrap();
        m.index().await.unwrap();
        let r = m
            .write_note(
                "feedback",
                "Prices are in cents",
                "Every price in PRICES is in cents, never euros.",
                &["shop/prices.py".into()],
            )
            .await
            .unwrap();
        assert!(r.contains("linked to shop/prices.py"), "{r}");
        m.write_note("user", "Answers in British English", "The user writes British English.", &[]).await.unwrap();
        // The user note went to the global store.
        assert_eq!(m.global.as_ref().unwrap().len(), 1);
        let recalled = m.recall("change how prices are shown, in cents or euros?", 200).await;
        assert!(recalled.contains("Prices are in cents"), "{recalled}");
        assert!(m.recall("unrelated xyzzy", 200).await.is_empty());
        assert_eq!(m.notes().len(), 2);
        assert!(m.forget("Prices are in cents").unwrap());
        assert_eq!(m.notes().len(), 1);
    }
}

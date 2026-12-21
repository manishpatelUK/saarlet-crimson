//! The memory store: immutable segments of memory-mapped binary files.
//!
//! ```text
//! manifest.json   format, segments (oldest first), embedding model and dimension
//! seg-<n>/
//!   nodes.bin     header, then 48-byte records sorted by id
//!   strings.bin   the text the records point into
//!   edges.bin     header, then 24-byte records sorted by (from, to)
//!   vectors.bin   header (dimension), then per row: id, scale, dimension × i8
//!   lexical.bin   header, term table sorted by term, postings (node record indexes)
//!   deleted.bin   header, then sorted ids removed by this segment
//! ```
//!
//! A segment is written once and never changed. A node in a newer segment replaces the same id in
//! older ones, together with its outgoing edges and its vector; `deleted.bin` removes ids. When there
//! are many segments they are merged into one. Opening a store maps the files; nothing is parsed.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use memmap2::Mmap;
use serde::{Deserialize, Serialize};

const FORMAT: u32 = 1;
const NODE_SIZE: usize = 48;
const EDGE_SIZE: usize = 24;
const HEADER: usize = 16;
/// Merge when there are more segments than this.
const MAX_SEGMENTS: usize = 8;

/// A node's id: a hash of its key.
pub fn id_of(key: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Kind {
    File = 1,
    Function = 2,
    Method = 3,
    Type = 4,
    Interface = 5,
    Module = 6,
    Note = 10,
}

impl Kind {
    fn from_u8(b: u8) -> Option<Kind> {
        Some(match b {
            1 => Kind::File,
            2 => Kind::Function,
            3 => Kind::Method,
            4 => Kind::Type,
            5 => Kind::Interface,
            6 => Kind::Module,
            10 => Kind::Note,
            _ => return None,
        })
    }

    pub fn word(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Function => "function",
            Kind::Method => "method",
            Kind::Type => "type",
            Kind::Interface => "interface",
            Kind::Module => "module",
            Kind::Note => "note",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Rel {
    /// A file defines a symbol; a type contains a method.
    Defines = 1,
    /// A symbol calls another (matched by name: inferred).
    Calls = 2,
    /// A symbol mentions a type (matched by name: inferred).
    Uses = 3,
    /// A note is about a file or symbol.
    About = 4,
}

impl Rel {
    fn from_u8(b: u8) -> Option<Rel> {
        Some(match b {
            1 => Rel::Defines,
            2 => Rel::Calls,
            3 => Rel::Uses,
            4 => Rel::About,
            _ => return None,
        })
    }

    pub fn word(self) -> &'static str {
        match self {
            Rel::Defines => "defines",
            Rel::Calls => "calls",
            Rel::Uses => "uses",
            Rel::About => "about",
        }
    }
}

/// A node as written and read.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: u64,
    pub kind: Kind,
    /// The name shown: a symbol's qualified name, a file's path, a note's title.
    pub label: String,
    /// The file it is in ("" for notes).
    pub file: String,
    pub line: u32,
    /// A one-line summary, or a note's body.
    pub text: String,
    /// Seconds since 1970.
    pub updated: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edge {
    pub from: u64,
    pub to: u64,
    pub rel: Rel,
    /// 0–100: 100 for facts read from the code, less for inferred ones.
    pub confidence: u8,
}

/// What one write adds and removes.
#[derive(Debug, Default)]
pub struct Batch {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// Embeddings of some of `nodes` (or of nodes already stored, to add one).
    pub vectors: Vec<(u64, Vec<f32>)>,
    pub delete: Vec<u64>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.edges.is_empty() && self.vectors.is_empty() && self.delete.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub segments: Vec<String>,
    pub next_segment: u32,
    #[serde(default)]
    pub embedding_model: Option<String>,
    #[serde(default)]
    pub dimension: u32,
    /// Free-form state of the indexer (file times), kept with the store.
    #[serde(default)]
    pub files: HashMap<String, (u64, u64)>,
}

struct Segment {
    nodes: Option<Mmap>,
    strings: Option<Mmap>,
    edges: Option<Mmap>,
    /// The same edges sorted by target, for incoming edges.
    redges: Option<Mmap>,
    vectors: Option<Mmap>,
    lexical: Option<Mmap>,
    deleted: Option<Mmap>,
}

fn map(path: &Path) -> std::io::Result<Option<Mmap>> {
    match File::open(path) {
        Ok(f) => {
            if f.metadata()?.len() == 0 {
                return Ok(None);
            }
            // Safety: segment files are never modified after they are written; a merge writes new
            // files and removes old ones only after the manifest stops naming them.
            Ok(Some(unsafe { Mmap::map(&f)? }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn f32_at(b: &[u8], at: usize) -> f32 {
    f32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn count(m: &Option<Mmap>) -> usize {
    m.as_ref().map(|m| u32_at(m, 8) as usize).unwrap_or(0)
}

impl Segment {
    fn open(dir: &Path) -> std::io::Result<Segment> {
        let s = Segment {
            nodes: map(&dir.join("nodes.bin"))?,
            strings: map(&dir.join("strings.bin"))?,
            edges: map(&dir.join("edges.bin"))?,
            redges: map(&dir.join("redges.bin"))?,
            vectors: map(&dir.join("vectors.bin"))?,
            lexical: map(&dir.join("lexical.bin"))?,
            deleted: map(&dir.join("deleted.bin"))?,
        };
        for (m, magic) in [
            (&s.nodes, b"CRMN"),
            (&s.edges, b"CRME"),
            (&s.redges, b"CRME"),
            (&s.vectors, b"CRMV"),
            (&s.lexical, b"CRML"),
            (&s.deleted, b"CRMD"),
        ] {
            if let Some(m) = m
                && (m.len() < HEADER || &m[..4] != magic || u32_at(m, 4) != FORMAT)
            {
                return Err(std::io::Error::other(format!(
                    "{} is not a memory segment of this version",
                    dir.display()
                )));
            }
        }
        Ok(s)
    }

    fn str(&self, off: u32, len: u32) -> String {
        self.strings
            .as_ref()
            .and_then(|s| s.get(off as usize..off as usize + len as usize))
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    }

    fn node_count(&self) -> usize {
        count(&self.nodes)
    }

    fn node_id(&self, i: usize) -> u64 {
        u64_at(self.nodes.as_ref().unwrap(), HEADER + i * NODE_SIZE)
    }

    fn node(&self, i: usize) -> Option<Node> {
        let m = self.nodes.as_ref()?;
        let r = HEADER + i * NODE_SIZE;
        Some(Node {
            id: u64_at(m, r),
            kind: Kind::from_u8(m[r + 8])?,
            label: self.str(u32_at(m, r + 12), u32_at(m, r + 16)),
            file: self.str(u32_at(m, r + 20), u32_at(m, r + 24)),
            line: u32_at(m, r + 36),
            text: self.str(u32_at(m, r + 28), u32_at(m, r + 32)),
            updated: u64_at(m, r + 40),
        })
    }

    /// The record index of `id`, by binary search.
    fn find(&self, id: u64) -> Option<usize> {
        let (mut lo, mut hi) = (0, self.node_count());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.node_id(mid).cmp(&id) {
                std::cmp::Ordering::Equal => return Some(mid),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    fn edge(&self, i: usize) -> Option<Edge> {
        let m = self.edges.as_ref()?;
        let r = HEADER + i * EDGE_SIZE;
        Some(Edge { from: u64_at(m, r), to: u64_at(m, r + 8), rel: Rel::from_u8(m[r + 16])?, confidence: m[r + 17] })
    }

    /// The edges from `id` (a run in the sorted records).
    fn edges_from(&self, id: u64) -> Vec<Edge> {
        let n = count(&self.edges);
        let Some(m) = self.edges.as_ref() else { return Vec::new() };
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if u64_at(m, HEADER + mid * EDGE_SIZE) < id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (lo..n).map_while(|i| self.edge(i).filter(|e| e.from == id)).collect()
    }

    /// The edges to `id`, from `redges.bin` (records as in edges.bin, sorted by target).
    fn edges_to(&self, id: u64) -> Vec<Edge> {
        let n = count(&self.redges);
        let Some(m) = self.redges.as_ref() else { return Vec::new() };
        let rec = |i: usize| {
            let r = HEADER + i * EDGE_SIZE;
            Rel::from_u8(m[r + 16]).map(|rel| Edge {
                from: u64_at(m, r),
                to: u64_at(m, r + 8),
                rel,
                confidence: m[r + 17],
            })
        };
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if u64_at(m, HEADER + mid * EDGE_SIZE + 8) < id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (lo..n).map_while(|i| rec(i).filter(|e| e.to == id)).collect()
    }

    fn deleted(&self) -> Vec<u64> {
        let n = count(&self.deleted);
        self.deleted.as_ref().map(|m| (0..n).map(|i| u64_at(m, HEADER + i * 8)).collect()).unwrap_or_default()
    }

    /// Rows of `vectors.bin`: (id, scale, values).
    fn vector_rows(&self) -> impl Iterator<Item = (u64, f32, &[i8])> {
        let dim = self.vectors.as_ref().map(|m| u32_at(m, 12) as usize).unwrap_or(0);
        let n = count(&self.vectors);
        let row = 12 + dim;
        (0..n).filter_map(move |i| {
            let m = self.vectors.as_ref()?;
            let r = HEADER + i * row;
            let vals = &m[r + 12..r + 12 + dim];
            // Safety: i8 and u8 have the same size and alignment.
            let vals: &[i8] = unsafe { std::slice::from_raw_parts(vals.as_ptr() as *const i8, vals.len()) };
            Some((u64_at(m, r), f32_at(m, r + 8), vals))
        })
    }

    /// Node record indexes for a term.
    fn postings(&self, term: &str) -> Vec<u32> {
        let Some(m) = self.lexical.as_ref() else { return Vec::new() };
        let n = u32_at(m, 8) as usize;
        let strings_at = u32_at(m, 12) as usize;
        let entry = |i: usize| {
            let r = HEADER + i * 16;
            (u32_at(m, r) as usize, u32_at(m, r + 4) as usize, u32_at(m, r + 8) as usize, u32_at(m, r + 12) as usize)
        };
        let term_of = |i: usize| {
            let (off, len, _, _) = entry(i);
            &m[strings_at + off..strings_at + off + len]
        };
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match term_of(mid).cmp(term.as_bytes()) {
                std::cmp::Ordering::Equal => {
                    let (_, _, p_off, p_len) = entry(mid);
                    return (0..p_len).map(|k| u32_at(m, p_off + k * 4)).collect();
                }
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Vec::new()
    }
}

/// Splits text into lowercase search terms: words, and the parts of identifiers
/// (`ChatStream.next_event` → chatstream, chat, stream, next_event, next, event).
pub fn terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if word.is_empty() {
            continue;
        }
        let lower = word.to_lowercase();
        if lower.chars().count() >= 2 {
            out.push(lower.clone());
        }
        // snake_case and camelCase parts.
        let mut part = String::new();
        let mut prev_lower = false;
        let mut parts = Vec::new();
        for c in word.chars() {
            if (c == '_' || (c.is_uppercase() && prev_lower)) && !part.is_empty() {
                parts.push(std::mem::take(&mut part));
            }
            if c != '_' {
                part.push(c);
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
        }
        if !part.is_empty() {
            parts.push(part);
        }
        if parts.len() > 1 {
            for p in parts {
                let p = p.to_lowercase();
                if p.chars().count() >= 2 {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Quantises a vector to int8 with one scale; returns the scale (the values are normalised first).
pub fn quantise(v: &[f32]) -> (f32, Vec<i8>) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
    let max = v.iter().map(|x| (x / norm).abs()).fold(0.0f32, f32::max).max(1e-12);
    let scale = max / 127.0;
    (scale, v.iter().map(|x| ((x / norm) / scale).round().clamp(-127.0, 127.0) as i8).collect())
}

pub struct Store {
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Oldest first, as in the manifest.
    segments: Vec<Segment>,
}

/// A node found by a lookup, with the segment it came from (for its edges).
struct Found {
    seg: usize,
    node: Node,
}

impl Store {
    /// Opens the store in `dir`, creating it if needed.
    pub fn open(dir: &Path) -> std::io::Result<Store> {
        std::fs::create_dir_all(dir)?;
        let manifest: Manifest = match std::fs::read_to_string(dir.join("manifest.json")) {
            Ok(s) => serde_json::from_str(&s).map_err(std::io::Error::other)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Manifest { format: FORMAT, ..Default::default() },
            Err(e) => return Err(e),
        };
        if manifest.format != FORMAT {
            return Err(std::io::Error::other(format!("{} has memory format {}", dir.display(), manifest.format)));
        }
        let segments = manifest.segments.iter().map(|s| Segment::open(&dir.join(s))).collect::<Result<_, _>>()?;
        Ok(Store { dir: dir.to_path_buf(), manifest, segments })
    }

    fn save_manifest(&self) -> std::io::Result<()> {
        let tmp = self.dir.join("manifest.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.manifest).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, self.dir.join("manifest.json"))
    }

    /// Saves the indexer's state without writing a segment.
    pub fn set_files(&mut self, files: HashMap<String, (u64, u64)>) -> std::io::Result<()> {
        self.manifest.files = files;
        self.save_manifest()
    }

    /// The newest version of each id, newest segment first, skipping deleted ids.
    fn newest(&self, id: u64) -> Option<Found> {
        for (k, s) in self.segments.iter().enumerate().rev() {
            if let Some(i) = s.find(id) {
                return s.node(i).map(|node| Found { seg: k, node });
            }
            if s.deleted().binary_search(&id).is_ok() {
                return None;
            }
        }
        None
    }

    pub fn get(&self, id: u64) -> Option<Node> {
        self.newest(id).map(|f| f.node)
    }

    /// A node's outgoing edges (from the segment holding its newest version) and incoming ones (to it,
    /// from nodes that are still current).
    pub fn edges(&self, id: u64) -> Vec<Edge> {
        let Some(f) = self.newest(id) else { return Vec::new() };
        self.segments[f.seg].edges_from(id)
    }

    /// Edges to a node from nodes that are still current (each edge counts only from the segment that
    /// holds its source's current version).
    pub fn incoming(&self, id: u64) -> Vec<Edge> {
        let mut out = Vec::new();
        for (k, s) in self.segments.iter().enumerate() {
            for e in s.edges_to(id) {
                if self.current_in(k, e.from) {
                    out.push(e);
                }
            }
        }
        out
    }

    /// Every current node (for merging and for listings).
    pub fn all(&self) -> Vec<Node> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for s in self.segments.iter().rev() {
            for i in 0..s.node_count() {
                let id = s.node_id(i);
                if seen.insert(id)
                    && let Some(n) = s.node(i)
                {
                    out.push(n);
                }
            }
            seen.extend(s.deleted());
        }
        out
    }

    pub fn len(&self) -> usize {
        self.all().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether `seg`'s copy of `id` is the current one.
    fn current_in(&self, seg: usize, id: u64) -> bool {
        self.newest(id).is_some_and(|f| f.seg == seg)
    }

    /// Nodes matching the terms, with a score (more matched terms, rarer terms: higher).
    pub fn lexical(&self, query_terms: &[String]) -> Vec<(u64, f32)> {
        let total = self.segments.iter().map(|s| s.node_count()).sum::<usize>().max(1) as f32;
        let mut scores: HashMap<u64, f32> = HashMap::new();
        for t in query_terms {
            let mut hits = Vec::new();
            for (k, s) in self.segments.iter().enumerate() {
                for i in s.postings(t) {
                    let id = s.node_id(i as usize);
                    if self.current_in(k, id) {
                        hits.push(id);
                    }
                }
            }
            hits.sort();
            hits.dedup();
            let idf = (total / (1.0 + hits.len() as f32)).ln().max(0.1);
            for id in hits {
                *scores.entry(id).or_default() += idf;
            }
        }
        let mut v: Vec<(u64, f32)> = scores.into_iter().collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        v
    }

    /// The nearest nodes to `query` by cosine similarity (a full scan; vectors are normalised).
    pub fn nearest(&self, query: &[f32], k: usize) -> Vec<(u64, f32)> {
        if query.is_empty() || self.manifest.dimension as usize != query.len() {
            return Vec::new();
        }
        let norm = query.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
        let q: Vec<f32> = query.iter().map(|x| x / norm).collect();
        let mut seen = HashSet::new();
        let mut best: Vec<(u64, f32)> = Vec::new();
        for s in self.segments.iter().rev() {
            for (id, scale, vals) in s.vector_rows() {
                // The newest vector of a node that still exists.
                if !seen.insert(id) || self.get(id).is_none() {
                    continue;
                }
                let dot: f32 = vals.iter().zip(&q).map(|(v, x)| *v as f32 * x).sum::<f32>() * scale;
                best.push((id, dot));
            }
        }
        best.sort_by(|a, b| b.1.total_cmp(&a.1));
        best.truncate(k);
        best
    }

    /// Ids that have a vector.
    pub fn embedded(&self) -> HashSet<u64> {
        self.segments.iter().flat_map(|s| s.vector_rows().map(|(id, _, _)| id).collect::<Vec<_>>()).collect()
    }

    /// Writes a batch as a new segment; merges when there are many.
    pub fn write(&mut self, batch: Batch) -> std::io::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        if let Some((_, v)) = batch.vectors.first() {
            if self.manifest.dimension == 0 {
                self.manifest.dimension = v.len() as u32;
            }
            if v.len() as u32 != self.manifest.dimension {
                return Err(std::io::Error::other("an embedding of a different dimension than the store's"));
            }
        }
        let name = format!("seg-{}", self.manifest.next_segment);
        self.manifest.next_segment += 1;
        write_segment(&self.dir.join(&name), batch, self.manifest.dimension as usize)?;
        self.segments.push(Segment::open(&self.dir.join(&name))?);
        self.manifest.segments.push(name);
        self.save_manifest()?;
        if self.segments.len() > MAX_SEGMENTS {
            self.merge()?;
        }
        Ok(())
    }

    /// Drops every vector (the embedding model changed); nodes and edges stay.
    pub fn drop_vectors(&mut self, model: Option<String>) -> std::io::Result<()> {
        self.merge_with(false)?;
        self.manifest.dimension = 0;
        self.manifest.embedding_model = model;
        self.save_manifest()
    }

    /// Rewrites every current node, edge and vector into one segment.
    pub fn merge(&mut self) -> std::io::Result<()> {
        self.merge_with(true)
    }

    fn merge_with(&mut self, keep_vectors: bool) -> std::io::Result<()> {
        let nodes = self.all();
        let live: HashSet<u64> = nodes.iter().map(|n| n.id).collect();
        let mut edges = Vec::new();
        for n in &nodes {
            edges.extend(self.edges(n.id).into_iter().filter(|e| live.contains(&e.to)));
        }
        let mut vectors = Vec::new();
        let mut seen = HashSet::new();
        for s in self.segments.iter().rev().filter(|_| keep_vectors) {
            for (id, scale, vals) in s.vector_rows() {
                if live.contains(&id) && seen.insert(id) {
                    vectors.push((id, vals.iter().map(|v| *v as f32 * scale).collect::<Vec<f32>>()));
                }
            }
        }
        let old = std::mem::take(&mut self.manifest.segments);
        self.segments.clear();
        let name = format!("seg-{}", self.manifest.next_segment);
        self.manifest.next_segment += 1;
        write_segment(
            &self.dir.join(&name),
            Batch { nodes, edges, vectors, delete: Vec::new() },
            self.manifest.dimension as usize,
        )?;
        self.segments.push(Segment::open(&self.dir.join(&name))?);
        self.manifest.segments = vec![name];
        self.save_manifest()?;
        for o in old {
            let _ = std::fs::remove_dir_all(self.dir.join(o));
        }
        Ok(())
    }
}

fn header(w: &mut Vec<u8>, magic: &[u8; 4], count: usize, extra: u32) {
    w.extend_from_slice(magic);
    w.extend_from_slice(&FORMAT.to_le_bytes());
    w.extend_from_slice(&(count as u32).to_le_bytes());
    w.extend_from_slice(&extra.to_le_bytes());
}

fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn write_segment(dir: &Path, mut b: Batch, dim: usize) -> std::io::Result<()> {
    let tmp = dir.with_extension("tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    // The last version of a node in a batch wins.
    b.nodes.reverse();
    let mut seen = HashSet::new();
    b.nodes.retain(|n| seen.insert(n.id));
    b.nodes.sort_by_key(|n| n.id);

    let mut strings: Vec<u8> = Vec::new();
    let mut interned: HashMap<String, (u32, u32)> = HashMap::new();
    let mut intern = |s: &str| -> (u32, u32) {
        if let Some(r) = interned.get(s) {
            return *r;
        }
        let r = (strings.len() as u32, s.len() as u32);
        strings.extend_from_slice(s.as_bytes());
        interned.insert(s.to_string(), r);
        r
    };
    let mut nodes = Vec::with_capacity(HEADER + b.nodes.len() * NODE_SIZE);
    header(&mut nodes, b"CRMN", b.nodes.len(), 0);
    let mut lexicon: HashMap<String, Vec<u32>> = HashMap::new();
    for (i, n) in b.nodes.iter().enumerate() {
        let (lo, ll) = intern(&n.label);
        let (fo, fl) = intern(&n.file);
        let (to, tl) = intern(&n.text);
        nodes.extend_from_slice(&n.id.to_le_bytes());
        nodes.extend_from_slice(&[n.kind as u8, 0, 0, 0]);
        for v in [lo, ll, fo, fl, to, tl, n.line] {
            nodes.extend_from_slice(&v.to_le_bytes());
        }
        nodes.extend_from_slice(&n.updated.to_le_bytes());
        let text = format!("{} {} {}", n.label, n.file, if n.kind == Kind::Note { n.text.as_str() } else { "" });
        for t in terms(&text) {
            lexicon.entry(t).or_default().push(i as u32);
        }
    }
    write_file(&tmp.join("nodes.bin"), &nodes)?;
    write_file(&tmp.join("strings.bin"), &strings)?;

    b.edges.sort_by_key(|e| (e.from, e.to, e.rel as u8));
    b.edges.dedup_by_key(|e| (e.from, e.to, e.rel as u8));
    let mut edges = Vec::with_capacity(HEADER + b.edges.len() * EDGE_SIZE);
    header(&mut edges, b"CRME", b.edges.len(), 0);
    for e in &b.edges {
        edges.extend_from_slice(&e.from.to_le_bytes());
        edges.extend_from_slice(&e.to.to_le_bytes());
        edges.extend_from_slice(&[e.rel as u8, e.confidence, 0, 0, 0, 0, 0, 0]);
    }
    write_file(&tmp.join("edges.bin"), &edges)?;
    let mut by_target = b.edges.clone();
    by_target.sort_by_key(|e| (e.to, e.from, e.rel as u8));
    let mut redges = Vec::with_capacity(HEADER + by_target.len() * EDGE_SIZE);
    header(&mut redges, b"CRME", by_target.len(), 0);
    for e in &by_target {
        redges.extend_from_slice(&e.from.to_le_bytes());
        redges.extend_from_slice(&e.to.to_le_bytes());
        redges.extend_from_slice(&[e.rel as u8, e.confidence, 0, 0, 0, 0, 0, 0]);
    }
    write_file(&tmp.join("redges.bin"), &redges)?;

    let mut vectors = Vec::new();
    header(&mut vectors, b"CRMV", b.vectors.len(), dim as u32);
    for (id, v) in &b.vectors {
        let (scale, q) = quantise(v);
        vectors.extend_from_slice(&id.to_le_bytes());
        vectors.extend_from_slice(&scale.to_le_bytes());
        vectors.extend(q.iter().map(|x| *x as u8));
    }
    write_file(&tmp.join("vectors.bin"), &vectors)?;

    // Lexical: [header][term table: off, len, postings offset, postings count][term strings][postings]
    let mut terms_sorted: Vec<(String, Vec<u32>)> = lexicon.into_iter().collect();
    terms_sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let table = HEADER + terms_sorted.len() * 16;
    let term_bytes: usize = terms_sorted.iter().map(|(t, _)| t.len()).sum();
    let mut lex = Vec::new();
    header(&mut lex, b"CRML", terms_sorted.len(), table as u32);
    let mut t_off = 0usize;
    let mut p_off = table + term_bytes;
    for (t, p) in &terms_sorted {
        for v in [t_off, t.len(), p_off, p.len()] {
            lex.extend_from_slice(&(v as u32).to_le_bytes());
        }
        t_off += t.len();
        p_off += p.len() * 4;
    }
    for (t, _) in &terms_sorted {
        lex.extend_from_slice(t.as_bytes());
    }
    for (_, p) in &terms_sorted {
        for i in p {
            lex.extend_from_slice(&i.to_le_bytes());
        }
    }
    write_file(&tmp.join("lexical.bin"), &lex)?;

    b.delete.sort();
    b.delete.dedup();
    let mut del = Vec::new();
    header(&mut del, b"CRMD", b.delete.len(), 0);
    for id in &b.delete {
        del.extend_from_slice(&id.to_le_bytes());
    }
    write_file(&tmp.join("deleted.bin"), &del)?;
    std::fs::rename(&tmp, dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(key: &str, kind: Kind, text: &str) -> Node {
        Node {
            id: id_of(key),
            kind,
            label: key.to_string(),
            file: "src/a.rs".into(),
            line: 3,
            text: text.into(),
            updated: 1,
        }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crimson-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn terms_split_identifiers() {
        assert_eq!(terms("ChatStream.next_event"), ["chat", "chatstream", "event", "next", "next_event", "stream"]);
    }

    #[test]
    fn newer_segments_win_and_deletes_stick() {
        let d = dir("versions");
        let mut s = Store::open(&d).unwrap();
        let a = node("parse_config", Kind::Function, "v1");
        let b = node("Config", Kind::Type, "");
        s.write(Batch {
            nodes: vec![a.clone(), b.clone()],
            edges: vec![Edge { from: a.id, to: b.id, rel: Rel::Uses, confidence: 60 }],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.edges(a.id).len(), 1);
        assert_eq!(s.incoming(b.id).len(), 1);
        // A new version of `a` without the edge; `b` deleted.
        s.write(Batch {
            nodes: vec![node("parse_config", Kind::Function, "v2")],
            delete: vec![b.id],
            ..Default::default()
        })
        .unwrap();
        let s = Store::open(&d).unwrap();
        assert_eq!(s.get(a.id).unwrap().text, "v2");
        assert!(s.get(b.id).is_none());
        assert!(s.edges(a.id).is_empty());
        assert!(s.incoming(b.id).is_empty());
        assert_eq!(s.len(), 1);
        assert_eq!(s.lexical(&terms("parse config")).first().map(|x| x.0), Some(a.id));
    }

    #[test]
    fn vectors_find_the_nearest_and_survive_a_merge() {
        let d = dir("vectors");
        let mut s = Store::open(&d).unwrap();
        for i in 0..12u32 {
            let n = node(&format!("n{i}"), Kind::Function, "");
            let mut v = vec![0.0f32; 8];
            v[(i % 8) as usize] = 1.0;
            v[((i + 1) % 8) as usize] = 0.05 * i as f32;
            s.write(Batch { vectors: vec![(n.id, v)], nodes: vec![n], ..Default::default() }).unwrap();
        }
        assert!(s.manifest.segments.len() <= MAX_SEGMENTS, "merged");
        let mut q = vec![0.0f32; 8];
        q[3] = 1.0;
        let hits = s.nearest(&q, 2);
        assert_eq!(hits[0].0, id_of("n3"));
        assert!(hits[0].1 > 0.9, "{hits:?}");
        assert_eq!(Store::open(&d).unwrap().len(), 12);
    }
}

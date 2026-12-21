//! What a source file defines and refers to, from tree-sitter's tags queries.

use std::path::Path;

use streaming_iterator::StreamingIterator;
use tree_sitter::{Language, Parser, Query, QueryCursor};

use crate::store::Kind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Go,
    Java,
}

impl Lang {
    pub fn of(path: &Path) -> Option<Lang> {
        Some(match path.extension()?.to_str()? {
            "rs" => Lang::Rust,
            "py" | "pyi" => Lang::Python,
            "js" | "mjs" | "cjs" | "jsx" => Lang::JavaScript,
            "ts" | "mts" | "cts" => Lang::TypeScript,
            "tsx" => Lang::Tsx,
            "go" => Lang::Go,
            "java" => Lang::Java,
            _ => return None,
        })
    }

    fn grammar(self) -> (Language, String) {
        let (l, q): (Language, &str) = match self {
            Lang::Rust => (tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::TAGS_QUERY),
            Lang::Python => (tree_sitter_python::LANGUAGE.into(), tree_sitter_python::TAGS_QUERY),
            Lang::JavaScript => (tree_sitter_javascript::LANGUAGE.into(), tree_sitter_javascript::TAGS_QUERY),
            // TypeScript's tags add to JavaScript's.
            Lang::TypeScript | Lang::Tsx => {
                let l = if self == Lang::Tsx {
                    tree_sitter_typescript::LANGUAGE_TSX
                } else {
                    tree_sitter_typescript::LANGUAGE_TYPESCRIPT
                };
                return (
                    l.into(),
                    format!("{}\n{}", tree_sitter_javascript::TAGS_QUERY, tree_sitter_typescript::TAGS_QUERY),
                );
            }
            Lang::Go => (tree_sitter_go::LANGUAGE.into(), tree_sitter_go::TAGS_QUERY),
            Lang::Java => (tree_sitter_java::LANGUAGE.into(), tree_sitter_java::TAGS_QUERY),
        };
        (l, q.to_string())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    pub name: String,
    /// `Type.method` for members, else the name.
    pub qualified: String,
    pub kind: Kind,
    /// 1-based.
    pub line: u32,
    pub end_line: u32,
    /// The first line of its doc comment, if any.
    pub doc: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    pub name: String,
    /// Calls (true) or other uses of a name (types, classes).
    pub call: bool,
    pub line: u32,
}

#[derive(Debug, Default, Clone)]
pub struct Facts {
    pub symbols: Vec<Symbol>,
    pub references: Vec<Reference>,
    /// The file's own doc comment, if any.
    pub doc: String,
}

/// Larger files are not parsed.
const MAX_BYTES: usize = 1_000_000;

pub fn extract(lang: Lang, source: &str) -> Facts {
    let mut facts = Facts { doc: file_doc(lang, source), ..Default::default() };
    if source.len() > MAX_BYTES {
        return facts;
    }
    let (language, tags) = lang.grammar();
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        return facts;
    }
    let Some(tree) = parser.parse(source, None) else { return facts };
    let Ok(query) = Query::new(&language, &tags) else { return facts };
    let names = query.capture_names();
    let lines: Vec<&str> = source.lines().collect();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, tree.root_node(), source.as_bytes());
    // (definition node range, symbol) to find enclosing types afterwards.
    let mut defs: Vec<(std::ops::Range<usize>, Symbol)> = Vec::new();
    while let Some(m) = matches.next() {
        let mut name = None;
        let mut role: Option<(&str, tree_sitter::Node)> = None;
        for c in m.captures() {
            let cap = names[c.index as usize];
            if cap == "name" {
                name = c.node.utf8_text(source.as_bytes()).ok();
            } else if cap.starts_with("definition.") || cap.starts_with("reference.") {
                role = Some((cap, c.node));
            }
        }
        let (Some(name), Some((cap, node))) = (name, role) else { continue };
        let name = name.trim().to_string();
        if name.is_empty() || name.len() > 200 {
            continue;
        }
        let line = node.start_position().row as u32 + 1;
        if let Some(what) = cap.strip_prefix("definition.") {
            let kind = match what {
                "function" | "macro" => Kind::Function,
                "method" => Kind::Method,
                "class" | "struct" | "type" | "enum" | "union" => Kind::Type,
                "interface" | "trait" => Kind::Interface,
                "module" | "namespace" => Kind::Module,
                _ => continue,
            };
            let doc = doc_above(lang, &lines, line as usize).unwrap_or_else(|| doc_below(lang, &lines, line as usize));
            defs.push((
                node.byte_range(),
                Symbol {
                    name: name.clone(),
                    qualified: name,
                    kind,
                    line,
                    end_line: node.end_position().row as u32 + 1,
                    doc,
                },
            ));
        } else {
            let call = cap == "reference.call";
            facts.references.push(Reference { name, call, line });
        }
    }
    // Members: a definition inside a type's range is qualified by it (and is a method).
    let types: Vec<(std::ops::Range<usize>, String)> = defs
        .iter()
        .filter(|(_, s)| matches!(s.kind, Kind::Type | Kind::Interface))
        .map(|(r, s)| (r.clone(), s.name.clone()))
        .collect();
    for (range, sym) in defs.iter_mut() {
        if matches!(sym.kind, Kind::Function | Kind::Method)
            && let Some((_, owner)) = types
                .iter()
                .filter(|(r, _)| r.start <= range.start && range.end <= r.end && *r != *range)
                .min_by_key(|(r, _)| r.end - r.start)
        {
            sym.qualified = format!("{owner}.{}", sym.name);
            sym.kind = Kind::Method;
        }
    }
    // Rust methods live in `impl` blocks, which the tags query does not name: use the impl's type.
    if lang == Lang::Rust {
        for (range, sym) in defs.iter_mut() {
            if sym.qualified == sym.name
                && let Some(owner) = rust_impl_owner(&tree, range.start, source)
            {
                sym.qualified = format!("{owner}.{}", sym.name);
                sym.kind = Kind::Method;
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    facts.symbols = defs.into_iter().map(|(_, s)| s).filter(|s| seen.insert((s.qualified.clone(), s.line))).collect();
    facts
}

fn rust_impl_owner(tree: &tree_sitter::Tree, byte: usize, source: &str) -> Option<String> {
    let mut node = tree.root_node().descendant_for_byte_range(byte, byte)?;
    while let Some(p) = node.parent() {
        if p.kind() == "impl_item" {
            let ty = p.child_by_field_name("type")?;
            let text = ty.utf8_text(source.as_bytes()).ok()?;
            // `Foo<T>` → Foo
            return Some(text.split('<').next().unwrap_or(text).trim().to_string());
        }
        node = p;
    }
    None
}

fn clean_doc(s: &str) -> String {
    let s = s.trim();
    let s = s.trim_start_matches(['/', '*', '#', '!', '"', '\'']).trim();
    let s = s.trim_end_matches(['*', '/', '"', '\'']).trim();
    crimson_like_shorten(s, 160)
}

fn crimson_like_shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

/// The comment just above a definition (`///`, `//`, `#`, `/** … */`), skipping attributes.
fn doc_above(lang: Lang, lines: &[&str], line: usize) -> Option<String> {
    let mut i = line.checked_sub(2)?;
    loop {
        let l = lines.get(i)?.trim();
        let attribute = l.starts_with("#[") || l.starts_with('@');
        if !attribute {
            break;
        }
        i = i.checked_sub(1)?;
    }
    let mut block = Vec::new();
    loop {
        let l = lines.get(i)?.trim();
        let comment = match lang {
            Lang::Python => l.starts_with('#'),
            _ => l.starts_with("//") || l.starts_with('*') || l.starts_with("/*"),
        };
        if !comment || l.starts_with("#!") {
            break;
        }
        block.push(l);
        if i == 0 {
            break;
        }
        i -= 1;
    }
    // The first line of the comment that says something.
    block.iter().rev().map(|l| clean_doc(l)).find(|l| !l.is_empty() && !l.starts_with('@'))
}

/// Python's docstring: the first line after the `def`/`class` line.
fn doc_below(lang: Lang, lines: &[&str], line: usize) -> String {
    if lang != Lang::Python {
        return String::new();
    }
    // Past the rest of a signature that spans lines, to the line ending with `:`.
    let mut i = line - 1;
    while i < lines.len() && !lines[i].trim_end().ends_with(':') && i < line + 5 {
        i += 1;
    }
    let next = lines.iter().skip(i + 1).map(|l| l.trim()).find(|l| !l.is_empty()).unwrap_or("");
    if next.starts_with("\"\"\"") || next.starts_with("'''") { clean_doc(next) } else { String::new() }
}

/// The file's leading doc comment (`//!`, a module docstring, a leading block comment).
fn file_doc(lang: Lang, source: &str) -> String {
    for l in source.lines().take(30) {
        let t = l.trim();
        if t.is_empty() || t.starts_with("#!") || t.starts_with("// SPDX") || t.starts_with("package ") {
            continue;
        }
        let doc = match lang {
            Lang::Rust => t.starts_with("//!"),
            Lang::Python => t.starts_with("\"\"\"") || t.starts_with("'''") || t.starts_with('#'),
            _ => t.starts_with("/**") || t.starts_with("//") || t.starts_with("/*"),
        };
        if doc {
            let c = clean_doc(t);
            if !c.is_empty() {
                return c;
            }
            continue;
        }
        break;
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust() {
        let src = r#"//! Streams chat replies.

/// Reads one server-sent event.
pub fn next_event(s: &mut Stream) -> Event {
    parse(s.read())
}

/// A reply stream.
pub struct Stream { buf: Vec<u8> }

impl Stream {
    /// Reads bytes.
    #[inline]
    pub fn read(&mut self) -> Vec<u8> { helper() }
}

trait Source { fn pull(&self); }
"#;
        let f = extract(Lang::Rust, src);
        assert_eq!(f.doc, "Streams chat replies.");
        let syms: Vec<(&str, Kind, u32, &str)> =
            f.symbols.iter().map(|s| (s.qualified.as_str(), s.kind, s.line, s.doc.as_str())).collect();
        assert!(syms.contains(&("next_event", Kind::Function, 4, "Reads one server-sent event.")), "{syms:?}");
        assert!(syms.contains(&("Stream", Kind::Type, 9, "A reply stream.")), "{syms:?}");
        assert!(syms.contains(&("Stream.read", Kind::Method, 14, "Reads bytes.")), "{syms:?}");
        assert!(syms.iter().any(|s| s.0 == "Source" && s.1 == Kind::Interface), "{syms:?}");
        let calls: Vec<&str> = f.references.iter().filter(|r| r.call).map(|r| r.name.as_str()).collect();
        assert!(calls.contains(&"parse") && calls.contains(&"helper"), "{calls:?}");
    }

    #[test]
    fn python() {
        let src = "\"\"\"Order totals.\"\"\"\nfrom shop.prices import price_of\n\n\nclass Cart:\n    def total(self):\n        \"\"\"The sum of prices.\"\"\"\n        return sum(price_of(i) for i in self.items)\n\n\ndef get_total(items):\n    # unused comment\n    return Cart().total()\n";
        let f = extract(Lang::Python, src);
        assert_eq!(f.doc, "Order totals.");
        let syms: Vec<(&str, Kind, &str)> =
            f.symbols.iter().map(|s| (s.qualified.as_str(), s.kind, s.doc.as_str())).collect();
        assert!(syms.contains(&("Cart", Kind::Type, "")), "{syms:?}");
        assert!(syms.contains(&("Cart.total", Kind::Method, "The sum of prices.")), "{syms:?}");
        assert!(syms.contains(&("get_total", Kind::Function, "")), "{syms:?}");
        assert!(f.references.iter().any(|r| r.call && r.name == "price_of"), "{:?}", f.references);
    }

    #[test]
    fn other_languages_parse() {
        for (path, src, want) in [
            (
                "a.ts",
                "interface Shape { area(): number }\nexport function makeShape(): Shape { return build() }\n",
                "makeShape",
            ),
            ("a.go", "package main\n// Add adds.\nfunc Add(a, b int) int { return sum(a, b) }\n", "Add"),
            ("A.java", "class A {\n  /** Runs it. */\n  void run() { go(); }\n}\n", "A.run"),
            ("a.js", "class Widget { render() { draw() } }\nfunction main() {}\n", "Widget.render"),
        ] {
            let f = extract(Lang::of(Path::new(path)).unwrap(), src);
            assert!(f.symbols.iter().any(|s| s.qualified == want), "{path}: {:?}", f.symbols);
        }
    }
}

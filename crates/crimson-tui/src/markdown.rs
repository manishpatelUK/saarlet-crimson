//! Markdown to styled, wrapped terminal lines, and the word wrapping everything else uses.
//!
//! A reply is re-rendered as it streams, so half-written Markdown (an unclosed code fence, a lone
//! `**`) must render sensibly; pulldown-cmark treats it as text or an open block, which is fine.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const ACCENT: Color = Color::Rgb(220, 60, 70);
pub const CODE: Color = Color::Rgb(230, 160, 90);

/// A line before wrapping: its spans, and the prefixes for its first and following rows.
#[derive(Debug, Default, Clone)]
struct Logical {
    spans: Vec<Span<'static>>,
    first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
    /// Code: no word wrapping, just cut at the width.
    code: bool,
}

/// Renders Markdown at `width` columns.
pub fn render(text: &str, width: u16, base: Style) -> Vec<Line<'static>> {
    let mut r = Renderer { base, ..Default::default() };
    r.run(text);
    let mut out = Vec::new();
    for l in r.lines {
        out.extend(wrap_prefixed(&l.spans, width, &l.first, &l.rest, l.code));
    }
    out
}

#[derive(Default)]
struct Renderer {
    base: Style,
    lines: Vec<Logical>,
    cur: Logical,
    styles: Vec<Style>,
    /// Prefix stack for block quotes and list items: (first row, following rows).
    indent: Vec<(String, String)>,
    /// The next row starts a list item: use its bullet.
    bullet: Option<()>,
    lists: Vec<Option<u64>>,
    in_code: bool,
    link: Option<String>,
    /// A blank line goes before the next block.
    gap: bool,
}

impl Renderer {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or(self.base)
    }

    fn push_style(&mut self, f: impl FnOnce(Style) -> Style) {
        let s = f(self.style());
        self.styles.push(s);
    }

    /// Row prefixes: the continuation indents of the enclosing blocks, and for the first row of a
    /// list item, its bullet in place of the innermost indent.
    fn prefixes(&mut self) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let dim = self.base.add_modifier(Modifier::DIM);
        let n = self.indent.len();
        let outer: String = self.indent[..n.saturating_sub(1)].iter().map(|(_, r)| r.as_str()).collect();
        let (f, r) = self.indent.last().cloned().unwrap_or_default();
        let first = if self.bullet.take().is_some() { format!("{outer}{f}") } else { format!("{outer}{r}") };
        (vec![Span::styled(first, dim)], vec![Span::styled(format!("{outer}{r}"), dim)])
    }

    fn start_block(&mut self) {
        self.flush();
        if self.gap && !self.lines.is_empty() {
            let dim = self.base.add_modifier(Modifier::DIM);
            let bar: String = self.indent.iter().map(|(_, r)| r.as_str()).collect();
            let bar = vec![Span::styled(bar.trim_end().to_string(), dim)];
            self.lines.push(Logical { first: bar.clone(), rest: bar, ..Default::default() });
        }
        self.gap = false;
    }

    fn flush(&mut self) {
        if self.cur.spans.is_empty() && self.bullet.is_none() {
            return;
        }
        let (first, rest) = self.prefixes();
        let mut l = std::mem::take(&mut self.cur);
        l.first = first;
        l.rest = rest;
        l.code = self.in_code;
        self.lines.push(l);
    }

    fn text(&mut self, t: &str) {
        let style = self.style();
        if self.in_code {
            let mut parts = t.split('\n').peekable();
            while let Some(p) = parts.next() {
                if !p.is_empty() {
                    self.cur.spans.push(Span::styled(p.to_string(), style));
                }
                if parts.peek().is_some() {
                    if self.cur.spans.is_empty() {
                        self.cur.spans.push(Span::styled(String::new(), style));
                    }
                    self.flush();
                }
            }
            return;
        }
        self.cur.spans.push(Span::styled(t.to_string(), style));
    }

    fn run(&mut self, text: &str) {
        let opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
        for ev in Parser::new_ext(text, opts) {
            match ev {
                Event::Start(tag) => self.start(tag),
                Event::End(tag) => self.end(tag),
                Event::Text(t) => self.text(&t),
                Event::Code(t) => {
                    let s = self.style().fg(CODE);
                    self.cur.spans.push(Span::styled(t.to_string(), s));
                }
                Event::SoftBreak => self.text(" "),
                Event::HardBreak => self.flush(),
                Event::Rule => {
                    self.start_block();
                    self.cur.spans.push(Span::styled("────────", self.base.add_modifier(Modifier::DIM)));
                    self.flush();
                    self.gap = true;
                }
                Event::TaskListMarker(done) => self.text(if done { "[x] " } else { "[ ] " }),
                Event::Html(t) | Event::InlineHtml(t) => self.text(&t),
                Event::InlineMath(t) | Event::DisplayMath(t) => self.text(&t),
                Event::FootnoteReference(t) => self.text(&format!("[{t}]")),
            }
        }
        self.flush();
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => self.start_block(),
            Tag::Heading { level, .. } => {
                self.start_block();
                let s = self.style().add_modifier(Modifier::BOLD);
                let s = if level == HeadingLevel::H1 || level == HeadingLevel::H2 { s.fg(ACCENT) } else { s };
                self.styles.push(s);
            }
            Tag::BlockQuote(_) => {
                self.start_block();
                self.indent.push(("│ ".into(), "│ ".into()));
            }
            Tag::CodeBlock(kind) => {
                self.start_block();
                if let CodeBlockKind::Fenced(lang) = kind
                    && !lang.is_empty()
                {
                    self.cur.spans.push(Span::styled(lang.to_string(), self.base.add_modifier(Modifier::DIM)));
                    self.flush();
                }
                self.in_code = true;
                self.indent.push(("  ".into(), "  ".into()));
                self.push_style(|s| s.fg(CODE));
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.start_block();
                } else {
                    self.flush();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let b = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let s = format!("{n}. ");
                        *n += 1;
                        s
                    }
                    _ => "• ".to_string(),
                };
                let w = b.width();
                self.indent.push((b, " ".repeat(w)));
                self.bullet = Some(());
            }
            Tag::Emphasis => self.push_style(|s| s.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(|s| s.add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(|s| s.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.link = Some(dest_url.to_string());
                self.push_style(|s| s.add_modifier(Modifier::UNDERLINED));
            }
            Tag::Table(_) => self.start_block(),
            Tag::TableHead | Tag::TableRow => self.flush(),
            Tag::TableCell if !self.cur.spans.is_empty() => {
                self.cur.spans.push(Span::styled(" │ ", self.base.add_modifier(Modifier::DIM)));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                self.gap = true;
            }
            TagEnd::Heading(_) => {
                self.styles.pop();
                self.flush();
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.indent.pop();
                self.gap = true;
            }
            TagEnd::CodeBlock => {
                self.flush();
                self.in_code = false;
                self.indent.pop();
                self.styles.pop();
                self.gap = true;
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.gap = true;
                }
            }
            TagEnd::Item => {
                self.flush();
                self.indent.pop();
                self.gap = false;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                if let Some(url) = self.link.take() {
                    let s = self.base.add_modifier(Modifier::DIM);
                    self.cur.spans.push(Span::styled(format!(" ({url})"), s));
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => self.flush(),
            TagEnd::Table => {
                self.flush();
                self.gap = true;
            }
            _ => {}
        }
    }
}

/// Word-wraps styled spans to `width` columns.
pub fn wrap(spans: &[Span<'static>], width: u16) -> Vec<Line<'static>> {
    wrap_prefixed(spans, width, &[], &[], false)
}

/// Word-wraps styled spans, starting the first row with `first` and the others with `rest`.
/// `hard`: cut at the width without looking for spaces (code).
pub fn wrap_prefixed(
    spans: &[Span<'static>],
    width: u16,
    first: &[Span<'static>],
    rest: &[Span<'static>],
    hard: bool,
) -> Vec<Line<'static>> {
    let width = width.max(4) as usize;
    let pw = |p: &[Span]| p.iter().map(|s| s.content.width()).sum::<usize>();
    // Split into words: (text, style, is_space).
    let mut words: Vec<(String, Style, bool)> = Vec::new();
    for s in spans {
        let mut cur = String::new();
        let mut space = None;
        for c in s.content.chars() {
            let sp = c == ' ' || c == '\t';
            if space.is_some_and(|x| x != sp) || (hard && !cur.is_empty()) {
                words.push((std::mem::take(&mut cur), s.style, space.unwrap_or(false)));
            }
            cur.push(if c == '\t' { ' ' } else { c });
            space = Some(sp);
        }
        if !cur.is_empty() {
            words.push((cur, s.style, space.unwrap_or(false)));
        }
    }
    let mut out = Vec::new();
    let mut row: Vec<Span<'static>> = first.to_vec();
    let mut used = pw(first);
    let mut row_has_text = false;
    // Spans before this index are the row's prefix, never trimmed.
    let mut keep = first.len();
    let new_row = |out: &mut Vec<Line<'static>>, row: &mut Vec<Span<'static>>, used: &mut usize, keep: &mut usize| {
        while row.len() > *keep && row.last().is_some_and(|s| s.content.trim().is_empty()) {
            row.pop();
        }
        out.push(Line::from(std::mem::take(row)));
        *row = rest.to_vec();
        *used = pw(rest);
        *keep = rest.len();
    };
    for (w, style, space) in words {
        let ww = w.width();
        if space && !hard {
            if !row_has_text {
                continue; // no spaces at the start of a wrapped row
            }
            if used + ww > width {
                new_row(&mut out, &mut row, &mut used, &mut keep);
                row_has_text = false;
                continue;
            }
            row.push(Span::styled(w, style));
            used += ww;
            continue;
        }
        if used + ww > width && row_has_text {
            new_row(&mut out, &mut row, &mut used, &mut keep);
            row_has_text = false;
        }
        if used + ww <= width {
            row.push(Span::styled(w, style));
            used += ww;
            row_has_text = true;
            continue;
        }
        // A word longer than a row: cut it by characters.
        let mut piece = String::new();
        for c in w.chars() {
            let cw = c.width().unwrap_or(0);
            if used + cw > width && (row_has_text || !piece.is_empty()) {
                if !piece.is_empty() {
                    row.push(Span::styled(std::mem::take(&mut piece), style));
                }
                new_row(&mut out, &mut row, &mut used, &mut keep);
                row_has_text = false;
            }
            piece.push(c);
            used += cw;
        }
        if !piece.is_empty() {
            row.push(Span::styled(piece, style));
            row_has_text = true;
        }
    }
    out.push(Line::from(row));
    out
}

/// The plain text of a line (tests, copying).
pub fn plain(l: &Line) -> String {
    l.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(md: &str, w: u16) -> Vec<String> {
        render(md, w, Style::default()).iter().map(|l| plain(l).trim_end().to_string()).collect()
    }

    #[test]
    fn wrapping_words() {
        let l = wrap(&[Span::raw("the quick brown fox jumps")], 10);
        let t: Vec<String> = l.iter().map(plain).collect();
        assert_eq!(t, ["the quick", "brown fox", "jumps"]);
        for l in &l {
            assert!(plain(l).width() <= 10);
        }
    }

    #[test]
    fn long_words_and_wide_characters_are_cut() {
        let t: Vec<String> = wrap(&[Span::raw("abcdefghijkl 思思思思思")], 5).iter().map(plain).collect();
        assert_eq!(t, ["abcde", "fghij", "kl", "思思", "思思", "思"]);
    }

    #[test]
    fn markdown_blocks() {
        let md = "# Title\n\nSome *text* and `code`.\n\n- one\n- two\n  that wraps here\n\n1. a\n2. b\n\n```rust\nfn main() {}\n```\n\n> quoted";
        assert_eq!(
            text(md, 14),
            [
                "Title",
                "",
                "Some text and",
                "code.",
                "",
                "• one",
                "• two that",
                "  wraps here",
                "",
                "1. a",
                "2. b",
                "",
                "rust",
                "  fn main() {}",
                "",
                "│ quoted",
            ]
        );
    }

    #[test]
    fn an_unclosed_fence_while_streaming() {
        assert_eq!(text("Here:\n\n```py\nprint(1)", 40), ["Here:", "", "py", "  print(1)"]);
    }

    #[test]
    fn links_show_their_address() {
        assert_eq!(text("[docs](https://x.y)", 40), ["docs (https://x.y)"]);
    }
}

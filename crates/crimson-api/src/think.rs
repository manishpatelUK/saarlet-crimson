//! Separating a reasoning model's thinking from its answer, as the text streams in.
//!
//! Reasoning models write their thinking at the start of the reply, between `<think>` and
//! `</think>`. Some chat templates open the thinking themselves, so the reply has a `</think>` but no
//! `<think>`: everything before it was thinking. Rules:
//!
//! - `<think>` opens thinking only at the very start of the reply (after whitespace);
//! - the first `</think>` ends the thinking; after it, everything is answer, tags included;
//! - a tag can be split across deltas, so a possible start of one is held back until the next delta.

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

/// What the splitter found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Answer text.
    Text(String),
    /// Thinking text.
    Thinking(String),
    /// A `</think>` came with no `<think>` before it: every [`Piece::Text`] so far was thinking.
    WasThinking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    /// Nothing but whitespace yet.
    #[default]
    Start,
    /// After `<think>`.
    Thinking,
    /// Text with no tag yet: answer, unless a `</think>` shows it was thinking.
    Untagged,
    /// The thinking is over (or there was none and a tag can no longer come).
    Answer,
}

#[derive(Debug, Default)]
pub struct ThinkSplitter {
    held: String,
    state: State,
    /// Drop whitespace at the start of the answer, which can arrive in several deltas.
    trim: bool,
}

impl ThinkSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the model is known to be inside its thinking.
    pub fn thinking(&self) -> bool {
        self.state == State::Thinking
    }

    /// Feeds a delta of the reply.
    pub fn push(&mut self, delta: &str) -> Vec<Piece> {
        let mut out = Vec::new();
        self.held.push_str(delta);
        loop {
            match self.state {
                State::Start => {
                    let t = self.held.trim_start();
                    if let Some(rest) = t.strip_prefix(OPEN) {
                        self.held = rest.to_string();
                        self.state = State::Thinking;
                    } else if OPEN.starts_with(t) {
                        return out; // empty, whitespace, or the start of `<think>`
                    } else {
                        self.state = State::Untagged;
                    }
                }
                State::Thinking | State::Untagged => {
                    if let Some(p) = self.held.find(CLOSE) {
                        let before: String = self.held.drain(..p).collect();
                        self.held.drain(..CLOSE.len());
                        if !before.is_empty() {
                            out.push(Piece::Thinking(before));
                        }
                        if self.state == State::Untagged {
                            out.push(Piece::WasThinking);
                        }
                        self.state = State::Answer;
                        self.trim = true;
                    } else {
                        let cut = self.held.len() - partial(&self.held, CLOSE);
                        let s: String = self.held.drain(..cut).collect();
                        if !s.is_empty() {
                            out.push(if self.state == State::Thinking { Piece::Thinking(s) } else { Piece::Text(s) });
                        }
                        return out;
                    }
                }
                State::Answer => {
                    let mut s = std::mem::take(&mut self.held);
                    if self.trim {
                        s = s.trim_start().to_string();
                        self.trim = s.is_empty();
                    }
                    if !s.is_empty() {
                        out.push(Piece::Text(s));
                    }
                    return out;
                }
            }
        }
    }

    /// At the end of the reply: whatever was held back.
    pub fn finish(&mut self) -> Vec<Piece> {
        let s = std::mem::take(&mut self.held);
        if s.is_empty() || (self.trim && s.trim().is_empty()) {
            return Vec::new();
        }
        vec![if self.state == State::Thinking { Piece::Thinking(s) } else { Piece::Text(s) }]
    }
}

/// The length of the longest suffix of `s` that is a proper prefix of `tag`.
fn partial(s: &str, tag: &str) -> usize {
    (1..tag.len()).rev().find(|&n| s.ends_with(&tag[..n])).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds the chunks; returns (thinking, answer), applying `WasThinking`.
    fn run(chunks: &[&str]) -> (String, String) {
        let mut s = ThinkSplitter::new();
        let (mut think, mut text) = (String::new(), String::new());
        let mut pieces: Vec<Piece> = chunks.iter().flat_map(|c| s.push(c)).collect();
        pieces.extend(s.finish());
        for p in pieces {
            match p {
                Piece::Text(t) => text.push_str(&t),
                Piece::Thinking(t) => think.push_str(&t),
                Piece::WasThinking => think = std::mem::take(&mut text) + &think,
            }
        }
        (think, text)
    }

    /// Every way of cutting `s` in two, and one character at a time.
    fn check(s: &str, want: (&str, &str)) {
        let want = (want.0.to_string(), want.1.to_string());
        for i in (0..=s.len()).filter(|&i| s.is_char_boundary(i)) {
            assert_eq!(run(&[&s[..i], &s[i..]]), want, "split at {i}");
        }
        let chars: Vec<String> = s.chars().map(String::from).collect();
        let refs: Vec<&str> = chars.iter().map(String::as_str).collect();
        assert_eq!(run(&refs), want, "one character at a time");
    }

    #[test]
    fn plain_answer() {
        check("Hello world", ("", "Hello world"));
    }

    #[test]
    fn thinking_then_answer() {
        check("<think>\nLet me see: 2 < 3.\n</think>\n\nYes, 2 < 3.", ("\nLet me see: 2 < 3.\n", "Yes, 2 < 3."));
    }

    #[test]
    fn leading_whitespace_before_the_tag() {
        check("\n <think>t</think> a", ("t", "a"));
    }

    #[test]
    fn template_opened_thinking() {
        check("Hmm, ok — é.\n</think>\n\nThe answer.", ("Hmm, ok — é.\n", "The answer."));
    }

    #[test]
    fn tags_after_the_thinking_are_answer() {
        check("<think>t</think>Use </think> and <think> tags.", ("t", "Use </think> and <think> tags."));
    }

    #[test]
    fn a_tag_mid_answer_is_text() {
        check("Write <think> to start.", ("", "Write <think> to start."));
    }

    #[test]
    fn unfinished_tags_are_text() {
        check("a <thi", ("", "a <thi"));
        check("x </thin", ("", "x </thin"));
        check("<thi", ("", "<thi"));
    }

    #[test]
    fn unclosed_thinking_stays_thinking() {
        check("<think>still going", ("still going", ""));
    }

    #[test]
    fn empty_thinking() {
        check("<think>\n\n</think>\n\nHi", ("\n\n", "Hi"));
    }
}

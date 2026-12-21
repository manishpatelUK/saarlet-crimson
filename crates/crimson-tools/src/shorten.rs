//! Keeping tool output small enough for a local model's context.

/// Keeps the first `head` and last `tail` lines (and at most `max_chars` in all), noting what was
/// left out. Returns the text and whether anything was cut.
pub fn head_tail(text: &str, head: usize, tail: usize, max_chars: usize) -> (String, bool) {
    let lines: Vec<&str> = text.lines().collect();
    let mut cut = false;
    let mut out = if lines.len() > head + tail {
        cut = true;
        let omitted = lines.len() - head - tail;
        format!(
            "{}\n… ({omitted} lines left out) …\n{}",
            lines[..head].join("\n"),
            lines[lines.len() - tail..].join("\n")
        )
    } else {
        text.trim_end_matches('\n').to_string()
    };
    if out.chars().count() > max_chars {
        cut = true;
        let half = max_chars / 2;
        let start: String = out.chars().take(half).collect();
        let end: String = {
            let v: Vec<char> = out.chars().collect();
            v[v.len() - half..].iter().collect()
        };
        out = format!("{start}\n… (output shortened) …\n{end}");
    }
    (out, cut)
}

/// Cuts one long line.
pub fn line(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max).collect();
        format!("{t}… ({} more characters)", s.chars().count() - max)
    }
}

/// Removes terminal colour and cursor escapes from command output.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    // CSI: parameters, then one final byte in @..~
                    for d in chars.by_ref() {
                        if ('@'..='~').contains(&d) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ESC \
                    chars.next();
                    while let Some(d) = chars.next() {
                        if d == '\u{7}' || (d == '\u{1b}' && chars.peek() == Some(&'\\')) {
                            if d == '\u{1b}' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        } else if c == '\r' {
            // Progress bars rewrite a line with \r: keep only what follows the last one.
            if chars.peek() != Some(&'\n') {
                if let Some(nl) = out.rfind('\n') {
                    out.truncate(nl + 1);
                } else {
                    out.clear();
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_and_tail() {
        let t: String = (1..=10).map(|i| format!("l{i}\n")).collect();
        let (s, cut) = head_tail(&t, 2, 2, 10_000);
        assert!(cut);
        assert_eq!(s, "l1\nl2\n… (6 lines left out) …\nl9\nl10");
        assert_eq!(head_tail("a\nb\n", 2, 2, 100), ("a\nb".to_string(), false));
        let (s, cut) = head_tail(&"x".repeat(100), 5, 5, 20);
        assert!(cut && s.contains("output shortened"));
    }

    #[test]
    fn escapes_and_progress_bars() {
        assert_eq!(strip_ansi("\u{1b}[31merror\u{1b}[0m: x"), "error: x");
        assert_eq!(strip_ansi("10%\r50%\r100%\ndone\r\n"), "100%\ndone\r\n".replace('\r', ""));
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}ok"), "ok");
    }
}

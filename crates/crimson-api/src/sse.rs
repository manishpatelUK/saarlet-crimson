//! Server-sent events: bytes in, `data` payloads out.
//!
//! Bytes are buffered, not strings: an event, and a multi-byte character, can be split across
//! network reads. Lines end in `\n`, `\r\n` or `\r`; a blank line ends an event; several `data:`
//! lines of one event are joined with `\n`; comments (`:`) and other fields are ignored.

#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    data: Vec<String>,
    /// The previous chunk ended in `\r`: a `\n` starting the next one belongs to it.
    after_cr: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds bytes; returns the `data` of every event they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut bytes = bytes;
        if self.after_cr && bytes.first() == Some(&b'\n') {
            bytes = &bytes[1..];
        }
        self.after_cr = false;
        self.buf.extend_from_slice(bytes);
        let mut start = 0;
        let mut i = 0;
        while i < self.buf.len() {
            let b = self.buf[i];
            if b == b'\n' || b == b'\r' {
                let line = String::from_utf8_lossy(&self.buf[start..i]).into_owned();
                let mut next = i + 1;
                if b == b'\r' {
                    if next < self.buf.len() {
                        if self.buf[next] == b'\n' {
                            next += 1;
                        }
                    } else {
                        self.after_cr = true;
                    }
                }
                self.line(&line, &mut out);
                start = next;
                i = next;
            } else {
                i += 1;
            }
        }
        self.buf.drain(..start);
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<String>) {
        if line.is_empty() {
            if !self.data.is_empty() {
                out.push(self.data.join("\n"));
                self.data.clear();
            }
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.find(':') {
            Some(p) => (&line[..p], &line[p + 1..]),
            None => (line, ""),
        };
        if field == "data" {
            self.data.push(value.strip_prefix(' ').unwrap_or(value).to_string());
        }
    }

    /// At the end of the stream: an event the server did not end with a blank line.
    pub fn finish(&mut self) -> Option<String> {
        if !self.buf.is_empty() {
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned();
            let mut out = Vec::new();
            self.line(&line, &mut out);
        }
        (!self.data.is_empty()).then(|| std::mem::take(&mut self.data).join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(chunks: &[&[u8]]) -> Vec<String> {
        let mut p = SseParser::new();
        let mut out: Vec<String> = chunks.iter().flat_map(|c| p.push(c)).collect();
        out.extend(p.finish());
        out
    }

    #[test]
    fn events_in_one_chunk() {
        let s = b"data: {\"a\":1}\n\ndata: [DONE]\n\n";
        assert_eq!(all(&[s]), vec!["{\"a\":1}", "[DONE]"]);
    }

    #[test]
    fn every_split_point_gives_the_same_events() {
        // "é" and "思" are multi-byte: splitting inside them must not corrupt them.
        let s =
            "data: {\"c\":\"é思\"}\r\n\r\n: keep-alive\n\ndata: a\ndata: b\n\nevent: x\ndata: [DONE]\n\n".as_bytes();
        let want = vec!["{\"c\":\"é思\"}".to_string(), "a\nb".into(), "[DONE]".into()];
        for i in 0..=s.len() {
            assert_eq!(all(&[&s[..i], &s[i..]]), want, "split at {i}");
        }
        let bytes: Vec<&[u8]> = s.chunks(1).collect();
        assert_eq!(all(&bytes), want);
    }

    #[test]
    fn bare_carriage_returns_end_lines() {
        assert_eq!(all(&[b"data: x\r\rdata: y\r\r"]), vec!["x", "y"]);
    }

    #[test]
    fn an_unterminated_last_event_is_kept() {
        assert_eq!(all(&[b"data: {\"error\":{}}"]), vec!["{\"error\":{}}"]);
    }
}

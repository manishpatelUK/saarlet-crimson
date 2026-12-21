//! Reading a tool call a model wrote as text with broken JSON.
//!
//! Small models often put code with quotes into a JSON string without escaping them (a Python
//! docstring's `"""`), so the node cannot read the call and passes it on as text. The repair
//! escapes every quote inside a string that is not followed by JSON structure (`,` `}` `]` `:`).
//! The result is used only if it reads as `{"name": <one of the agent's tools>, "arguments": {…}}`.

use crimson_api::ToolCall;

/// The tool call in `text`, if a repair reads as one.
pub fn salvage(text: &str, tools: &[&str]) -> Option<ToolCall> {
    let body = match text.find("<tool_call>") {
        Some(i) => {
            let rest = &text[i + "<tool_call>".len()..];
            rest.find("</tool_call>").map(|j| &rest[..j]).unwrap_or(rest)
        }
        None => text,
    };
    let start = body.find('{')?;
    let end = body.rfind('}')?;
    let candidate = &body[start..=end];
    let v: serde_json::Value =
        serde_json::from_str(candidate).ok().or_else(|| serde_json::from_str(&escape_stray_quotes(candidate)).ok())?;
    let name = v.get("name")?.as_str()?;
    if !tools.contains(&name) {
        return None;
    }
    let arguments = match v.get("arguments")? {
        serde_json::Value::String(s) => {
            serde_json::from_str::<serde_json::Value>(s).ok().filter(|a| a.is_object())?;
            s.clone()
        }
        a if a.is_object() => a.to_string(),
        _ => return None,
    };
    let id = format!("call_text_{:08x}", fnv(candidate));
    Some(ToolCall { id, name: name.to_string(), arguments })
}

fn fnv(s: &str) -> u32 {
    s.bytes().fold(0x811c9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x01000193))
}

/// Escapes the quotes inside strings that do not end the string.
fn escape_stray_quotes(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 16);
    let mut in_string = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if !in_string {
            if c == '"' {
                in_string = true;
            }
            out.push(c);
        } else if c == '\\' {
            out.push(c);
            if let Some(&n) = chars.get(i + 1) {
                out.push(n);
                i += 1;
            }
        } else if c == '"' {
            let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, None | Some(',' | '}' | ']' | ':')) {
                in_string = false;
                out.push(c);
            } else {
                out.push_str("\\\"");
            }
        } else if c == '\n' {
            out.push_str("\\n");
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescaped_docstring_quotes_are_repaired() {
        let text = r#"<tool_call>
{"name": "edit", "arguments": {"path": "m.py", "old_text": """"Doc."""\n\n\ndef f():\n    return 1\n", "new_text": """"Doc."""\nimport re\n"}}
</tool_call>"#;
        let c = salvage(text, &["edit"]).unwrap();
        let a: serde_json::Value = serde_json::from_str(&c.arguments).unwrap();
        assert_eq!(a["old_text"], "\"\"\"Doc.\"\"\"\n\n\ndef f():\n    return 1\n");
        assert_eq!(a["new_text"], "\"\"\"Doc.\"\"\"\nimport re\n");
        // Not a tool of this agent, or not a call at all: nothing.
        assert!(salvage(text, &["read_file"]).is_none());
        assert!(salvage("I will now edit the file {as planned}.", &["edit"]).is_none());
        // Valid JSON in text form is read as it is.
        let c = salvage(r#"{"name": "read_file", "arguments": {"path": "a.py"}}"#, &["read_file"]).unwrap();
        assert_eq!(c.arguments, r#"{"path":"a.py"}"#);
    }
}

//! Reading a tool call a model wrote as text with broken JSON.
//!
//! Small models often put code with quotes into a JSON string without escaping them (a Python
//! docstring's `"""`), so the node cannot read the call and passes it on as text. The repair
//! escapes every quote inside a string that is not followed by JSON structure (`,` `}` `]` `:`).
//! The result is used only if the call ends the reply (prose may come before it, but not a code
//! fence around it), and it reads as `{"name": <one of the agent's tools>, "arguments": {…}}` with
//! arguments that tool takes. An answer that quotes a tool call (from a file, a page) and goes on
//! stays an answer.

use crimson_api::{ToolCall, ToolSpec};

/// The tool call a reply ends with, in text form: where it starts, and the block. Either the whole
/// reply is a JSON call, or it ends with a `<tool_call>` block (closed or cut off) outside any code
/// fence.
pub fn trailing_call(text: &str) -> Option<(usize, &str)> {
    let t = text.trim_end();
    let whole = t.trim_start();
    if whole.starts_with('{') && whole.ends_with('}') && whole.contains("\"name\"") && whole.contains("\"arguments\"") {
        return Some((t.len() - whole.len(), whole));
    }
    let i = t.rfind("<tool_call>")?;
    let block = &t[i..];
    if let Some(j) = block.find("</tool_call>")
        && j + "</tool_call>".len() != block.len()
    {
        return None;
    }
    if t[..i].matches("```").count() % 2 == 1 {
        return None;
    }
    Some((i, block))
}

/// Whether a reply ends with a tool call in text form.
pub fn is_text_call(text: &str) -> bool {
    trailing_call(text).is_some()
}

/// The tool call a reply ends with, if a repair reads as one.
pub fn salvage(text: &str, tools: &[ToolSpec]) -> Option<ToolCall> {
    let (_, block) = trailing_call(text)?;
    let t = block.trim();
    let body = match t.strip_prefix("<tool_call>") {
        Some(rest) => {
            let rest = rest.trim_end();
            let rest = rest.strip_suffix("</tool_call>").unwrap_or(rest);
            // One call, nothing after it.
            if rest.contains("<tool_call>") {
                return None;
            }
            rest.trim()
        }
        None => t,
    };
    if !body.starts_with('{') || !body.ends_with('}') {
        return None;
    }
    let candidate = body;
    let v: serde_json::Value =
        serde_json::from_str(candidate).ok().or_else(|| serde_json::from_str(&escape_stray_quotes(candidate)).ok())?;
    let name = v.get("name")?.as_str()?;
    let spec = tools.iter().find(|t| t.name == name)?;
    let args: serde_json::Value = match v.get("arguments")? {
        serde_json::Value::String(s) => serde_json::from_str(s).ok()?,
        a => a.clone(),
    };
    let args = args.as_object()?;
    // Only arguments the tool takes, and all it requires.
    let props = spec.parameters.get("properties").and_then(|p| p.as_object());
    if args.keys().any(|k| !props.is_some_and(|p| p.contains_key(k))) {
        return None;
    }
    let required = spec.parameters.get("required").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    if required.iter().filter_map(|r| r.as_str()).any(|r| !args.contains_key(r)) {
        return None;
    }
    let arguments = serde_json::Value::Object(args.clone()).to_string();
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

    fn specs() -> Vec<ToolSpec> {
        let spec = |name: &str, props: &[&str], required: &[&str]| ToolSpec {
            name: name.into(),
            description: String::new(),
            parameters: serde_json::json!({"type": "object",
                "properties": props.iter().map(|p| (p.to_string(), serde_json::json!({"type": "string"}))).collect::<serde_json::Map<_, _>>(),
                "required": required}),
        };
        vec![
            spec("edit", &["path", "old_text", "new_text"], &["path", "old_text", "new_text"]),
            spec("read_file", &["path"], &["path"]),
        ]
    }

    #[test]
    fn a_quoted_call_stays_an_answer() {
        let quoted = "The log shows the model wrote:\n<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.py\"}}\n</tool_call>\nwhich failed.";
        assert!(salvage(quoted, &specs()).is_none());
        let fenced =
            "It wrote:\n```\n<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.py\"}}\n</tool_call>";
        assert!(salvage(fenced, &specs()).is_none());
        // Prose, then the model's own call at the end: read.
        let own =
            "Let me read it.<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.py\"}}\n</tool_call>";
        assert_eq!(salvage(own, &specs()).unwrap().name, "read_file");
        assert_eq!(trailing_call(own).unwrap().0, "Let me read it.".len());
        // Unknown or missing arguments: not a call of that tool.
        assert!(salvage(r#"{"name": "read_file", "arguments": {"file": "a.py"}}"#, &specs()).is_none());
        assert!(salvage(r#"{"name": "edit", "arguments": {"path": "a.py"}}"#, &specs()).is_none());
    }

    #[test]
    fn unescaped_docstring_quotes_are_repaired() {
        let text = r#"<tool_call>
{"name": "edit", "arguments": {"path": "m.py", "old_text": """"Doc."""\n\n\ndef f():\n    return 1\n", "new_text": """"Doc."""\nimport re\n"}}
</tool_call>"#;
        let c = salvage(text, &specs()).unwrap();
        let a: serde_json::Value = serde_json::from_str(&c.arguments).unwrap();
        assert_eq!(a["old_text"], "\"\"\"Doc.\"\"\"\n\n\ndef f():\n    return 1\n");
        assert_eq!(a["new_text"], "\"\"\"Doc.\"\"\"\nimport re\n");
        // Not a tool of this agent, or not a call at all: nothing.
        assert!(salvage(text, &specs()[1..]).is_none());
        assert!(salvage("I will now edit the file {as planned}.", &specs()).is_none());
        // Valid JSON in text form is read as it is.
        let c = salvage(r#"{"name": "read_file", "arguments": {"path": "a.py"}}"#, &specs()).unwrap();
        assert_eq!(c.arguments, r#"{"path":"a.py"}"#);
    }
}

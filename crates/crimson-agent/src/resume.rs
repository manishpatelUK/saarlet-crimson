//! Rebuilding an agent's conversation from a session's event log.

use crimson_api::{Message, Role};
use crimson_session::Event;

use crate::compact;

/// What the log says about one agent.
#[derive(Debug, Default)]
pub struct Restored {
    /// The conversation after the system message.
    pub messages: Vec<Message>,
    /// The model and mode in use when the log ends, if it says.
    pub model: Option<String>,
    pub mode: Option<String>,
    /// Tool calls the session ended before answering (they got a "not run" result).
    pub repaired: usize,
}

/// Replays `events` for the agent `agent`.
pub fn restore(events: &[Event], agent: &str) -> Restored {
    let mut r = Restored::default();
    // Built with a placeholder system message so compaction's helpers apply unchanged.
    let mut msgs = vec![Message::new(Role::System, "")];
    for ev in events {
        match ev {
            Event::Start { model, mode, .. } => {
                if !model.is_empty() {
                    r.model = Some(model.clone());
                }
                r.mode = Some(mode.clone());
            }
            Event::User { agent: a, text, .. } if a == agent => {
                repair(&mut msgs, &mut r.repaired);
                msgs.push(Message::new(Role::User, text.clone()));
            }
            Event::Message { agent: a, message, .. } if a == agent => {
                if message.role != Role::Tool {
                    repair(&mut msgs, &mut r.repaired);
                }
                msgs.push(message.clone());
            }
            Event::Compacted { agent: a, summary, kept } if a == agent => {
                let kept = msgs.split_off(msgs.len().saturating_sub(*kept).max(1));
                msgs.truncate(1);
                compact::apply(&mut msgs, summary, kept);
            }
            Event::Model { model } => r.model = Some(model.clone()),
            Event::Mode { mode } => r.mode = Some(mode.clone()),
            _ => {}
        }
    }
    repair(&mut msgs, &mut r.repaired);
    msgs.remove(0);
    r.messages = msgs;
    r
}

/// Gives every tool call of the last assistant message a result, so the conversation is valid.
fn repair(msgs: &mut Vec<Message>, repaired: &mut usize) {
    let Some(i) = msgs.iter().rposition(|m| m.role == Role::Assistant) else { return };
    if msgs[i].tool_calls.is_empty() {
        return;
    }
    let answered: Vec<String> = msgs[i + 1..].iter().filter_map(|m| m.tool_call_id.clone()).collect();
    let missing: Vec<String> =
        msgs[i].tool_calls.iter().map(|c| c.id.clone()).filter(|id| !answered.contains(id)).collect();
    for id in missing {
        *repaired += 1;
        msgs.push(Message::tool_result(&id, "Unknown: the session ended before this call finished, so it may not have run or may have run only in part. Check before relying on it."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crimson_api::ToolCall;

    fn user(t: &str) -> Event {
        Event::User { agent: "lead".into(), text: t.into(), time: String::new() }
    }

    fn msg(m: Message) -> Event {
        Event::Message { agent: "lead".into(), message: m, thinking: None }
    }

    fn calls(ids: &[&str]) -> Message {
        Message {
            tool_calls: ids
                .iter()
                .map(|i| ToolCall { id: i.to_string(), name: "read_file".into(), arguments: "{}".into() })
                .collect(),
            ..Message::new(Role::Assistant, "")
        }
    }

    #[test]
    fn replays_compaction_and_repairs_an_interrupted_turn() {
        let events = vec![
            Event::Start {
                time: String::new(),
                project_path: String::new(),
                version: String::new(),
                model: "a".into(),
                mode: "ask".into(),
            },
            user("first"),
            msg(calls(&["1"])),
            msg(Message::tool_result("1", "x")),
            msg(Message::new(Role::Assistant, "did first")),
            user("second"),
            msg(Message::new(Role::Assistant, "did second")),
            Event::Compacted { agent: "lead".into(), summary: "S".into(), kept: 2 },
            Event::Model { model: "b".into() },
            user("third"),
            msg(calls(&["2", "3"])),
            msg(Message::tool_result("2", "y")),
            // The terminal closed here: call 3 never ran.
            Event::User { agent: "helper".into(), text: "not ours".into(), time: String::new() },
        ];
        let r = restore(&events, "lead");
        let shape: Vec<(Role, &str)> = r.messages.iter().map(|m| (m.role, m.content.as_str())).collect();
        assert_eq!(shape[0].0, Role::User);
        assert!(shape[0].1.contains("S") && shape[0].1.ends_with("second"), "summary joins the kept prompt");
        assert_eq!(
            &shape[1..],
            [
                (Role::Assistant, "did second"),
                (Role::User, "third"),
                (Role::Assistant, ""),
                (Role::Tool, "y"),
                (
                    Role::Tool,
                    "Unknown: the session ended before this call finished, so it may not have run or may have run only in part. Check before relying on it."
                ),
            ]
        );
        assert_eq!(r.messages.last().unwrap().tool_call_id.as_deref(), Some("3"));
        assert_eq!((r.model.as_deref(), r.mode.as_deref(), r.repaired), (Some("b"), Some("ask"), 1));
    }
}

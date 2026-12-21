//! Compaction: near the context limit, the earlier part of a conversation is replaced by a summary
//! the model writes, and the recent messages are kept whole.
//!
//! The cut is placed where the conversation stays valid: never between an assistant's tool calls
//! and their results.

use crimson_api::{ChatEvent, ChatRequest, Message, Piece, Role, ThinkSplitter};
use crimson_session::Event;
use tokio_util::sync::CancellationToken;

use crate::{Agent, Env, prompt};

/// Characters per token, roughly, for code and English (an under-estimate is safer: it compacts early).
const CHARS_PER_TOKEN: f64 = 3.2;
/// Compact when the conversation reaches this share of the context window.
const THRESHOLD: f64 = 0.70;
/// Keep roughly this share of the window as recent messages.
const KEEP: f64 = 0.25;

pub const SUMMARY_HEAD: &str = "Summary of the earlier part of this session:";

fn chars(m: &Message) -> usize {
    m.content.len() + m.tool_calls.iter().map(|c| c.name.len() + c.arguments.len() + 16).sum::<usize>() + 8
}

/// The conversation's size in tokens: the node's last count, or an estimate from its length.
pub fn estimate(agent: &Agent) -> usize {
    let est = (agent.messages.iter().map(chars).sum::<usize>() as f64 / CHARS_PER_TOKEN) as usize;
    est.max(agent.last_prompt_tokens as usize)
}

pub fn needed(agent: &Agent) -> bool {
    agent.messages.len() > 3 && estimate(agent) as f64 > THRESHOLD * agent.context_limit as f64
}

/// Where the kept part starts: the recent messages worth about [`KEEP`] of the window, moved forward
/// to a message that starts an exchange (a user message, or an assistant message). `None` when there
/// is nothing before it to summarise.
pub fn cut_point(messages: &[Message], context_limit: usize) -> Option<usize> {
    let budget = (KEEP * context_limit as f64 * CHARS_PER_TOKEN) as usize;
    let mut kept = 0;
    let mut i = messages.len();
    while i > 1 && kept + chars(&messages[i - 1]) <= budget {
        i -= 1;
        kept += chars(&messages[i]);
    }
    // Keep at least the last message.
    i = i.min(messages.len() - 1);
    while i < messages.len() && messages[i].role == Role::Tool {
        i += 1;
    }
    if i >= messages.len() {
        // Only tool results fit: cut before the assistant message that asked for them.
        i = messages.len() - 1;
        while i > 1 && messages[i].role == Role::Tool {
            i -= 1;
        }
    }
    (i >= 2).then_some(i)
}

/// The part to summarise, as text for the summariser.
fn transcript(messages: &[Message]) -> String {
    let cut = |s: &str, n: usize| crimson_tools::shorten::head_tail(s, n / 80, n / 80, n).0;
    let mut out = String::new();
    for m in messages {
        match m.role {
            Role::System => {}
            Role::User => out.push_str(&format!("\n## User\n{}\n", cut(&m.content, 4000))),
            Role::Assistant => {
                if !m.content.is_empty() {
                    out.push_str(&format!("\n## Assistant\n{}\n", cut(&m.content, 2000)));
                }
                for c in &m.tool_calls {
                    out.push_str(&format!("\n## Assistant calls {}\n{}\n", c.name, cut(&c.arguments, 1500)));
                }
            }
            Role::Tool => out.push_str(&format!("\n## Result\n{}\n", cut(&m.content, 1200))),
        }
    }
    out
}

/// Replaces the agent's earlier messages with a summary.
pub async fn compact(agent: &mut Agent, env: &Env, cancel: &CancellationToken) -> Result<(), String> {
    let cut = cut_point(&agent.messages, agent.context_limit).ok_or("nothing to summarise yet")?;
    let text = transcript(&agent.messages[1..cut]);
    // The summariser's own input must fit: keep the end of a very long transcript.
    let max_chars = (0.6 * agent.context_limit as f64 * CHARS_PER_TOKEN) as usize;
    let text = if text.len() > max_chars {
        let start = text.len() - max_chars;
        let start = (start..text.len()).find(|&i| text.is_char_boundary(i)).unwrap_or(start);
        format!("(the oldest part is left out)\n{}", &text[start..])
    } else {
        text
    };
    let req = ChatRequest {
        model: agent.model.clone(),
        messages: vec![Message::new(Role::System, prompt::SUMMARISE), Message::new(Role::User, text)],
        max_tokens: Some(1500),
        ..Default::default()
    };
    let mut stream = env.client.chat(&req).await.map_err(|e| e.to_string())?;
    let mut split = ThinkSplitter::new();
    let mut summary = String::new();
    loop {
        let ev = tokio::select! {
            ev = stream.next() => ev,
            _ = cancel.cancelled() => return Err("stopped".into()),
        };
        match ev {
            None => break,
            Some(Err(e)) => return Err(e.to_string()),
            Some(Ok(ChatEvent::Delta(d))) => take_text(split.push(&d), &mut summary),
            Some(Ok(_)) => {}
        }
    }
    take_text(split.finish(), &mut summary);
    let summary = summary.trim().to_string();
    if summary.is_empty() {
        return Err("the model wrote no summary".into());
    }
    let kept: Vec<Message> = agent.messages.split_off(cut);
    let n_kept = kept.len();
    agent.messages.truncate(1);
    apply(&mut agent.messages, &summary, kept);
    agent.last_prompt_tokens = 0;
    if let Some(s) = &env.session {
        let _ = s.lock().unwrap().append(&Event::Compacted { agent: agent.id.clone(), summary, kept: n_kept });
    }
    Ok(())
}

/// `[system]` + the summary + `kept`. A kept part starting with a user message takes the summary
/// into that message, so user messages do not follow each other.
pub fn apply(messages: &mut Vec<Message>, summary: &str, mut kept: Vec<Message>) {
    let head = format!("{SUMMARY_HEAD}\n{summary}");
    match kept.first_mut() {
        Some(m) if m.role == Role::User && !m.content.starts_with(SUMMARY_HEAD) => {
            m.content = format!("{head}\n\n---\n\n{}", m.content);
        }
        _ => messages.push(Message::new(Role::User, head)),
    }
    messages.extend(kept);
}

fn take_text(pieces: Vec<Piece>, out: &mut String) {
    for p in pieces {
        match p {
            Piece::Text(t) => out.push_str(&t),
            Piece::WasThinking => out.clear(),
            Piece::Thinking(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crimson_api::ToolCall;

    fn m(role: Role, n: usize) -> Message {
        Message::new(role, "x".repeat(n))
    }

    fn call(n: usize) -> Message {
        Message {
            tool_calls: vec![ToolCall { id: "c".into(), name: "read_file".into(), arguments: "x".repeat(n) }],
            ..Message::new(Role::Assistant, "")
        }
    }

    #[test]
    fn the_cut_keeps_calls_with_their_results() {
        // limit 1000 tokens: keep about 800 characters.
        let msgs = vec![
            m(Role::System, 100),
            m(Role::User, 100),
            call(100),
            m(Role::Tool, 2000),
            call(100),
            m(Role::Tool, 300),
            call(100),
            m(Role::Tool, 300),
        ];
        let cut = cut_point(&msgs, 1000).unwrap();
        assert_ne!(msgs[cut].role, Role::Tool);
        assert_eq!(cut, 6, "keeps the last call with its result: the one before it does not fit");

        // Nothing but the first exchange: nothing to summarise.
        assert_eq!(cut_point(&msgs[..3], 1000), None);
    }

    #[test]
    fn the_summary_joins_a_kept_user_message() {
        let mut msgs = vec![m(Role::System, 1)];
        apply(&mut msgs, "did things", vec![Message::new(Role::User, "next task")]);
        assert_eq!(msgs.len(), 2);
        assert!(msgs[1].content.starts_with(SUMMARY_HEAD) && msgs[1].content.ends_with("next task"));

        let mut msgs = vec![m(Role::System, 1)];
        apply(&mut msgs, "did things", vec![call(5), m(Role::Tool, 5)]);
        assert_eq!(
            msgs.iter().map(|m| m.role).collect::<Vec<_>>(),
            [Role::System, Role::User, Role::Assistant, Role::Tool]
        );
    }
}

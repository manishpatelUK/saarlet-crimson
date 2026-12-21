//! The chat's state and what keys and stream events do to it. No terminal here: tests drive it.

use std::time::{Duration, Instant};

use crimson_api::{ChatEvent, Message, Model, Piece, Role, ThinkSplitter, Usage};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// One item of the transcript.
#[derive(Debug, Clone)]
pub enum Entry {
    User(String),
    Assistant(Reply),
    /// Information from Crimson (dim).
    Notice(String),
    Error(String),
}

/// An assistant reply, as it streams and after.
#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub text: String,
    pub thinking: String,
    /// Still streaming.
    pub live: bool,
    /// The model is in its thinking now.
    pub in_thinking: bool,
    pub started: Option<Instant>,
    pub first_token: Option<Instant>,
    pub thinking_ended: Option<Instant>,
    pub ended: Option<Instant>,
    pub finish: Option<String>,
    pub usage: Option<Usage>,
    pub stopped: bool,
    pub error: Option<String>,
}

impl Reply {
    /// Seconds the model spent thinking.
    pub fn thought_for(&self) -> Option<Duration> {
        let start = self.first_token?;
        Some(self.thinking_ended.or(self.ended).unwrap_or_else(Instant::now) - start)
    }

    /// Completion tokens per second, from first token to end.
    pub fn tokens_per_second(&self) -> Option<f64> {
        let n = self.usage?.completion_tokens;
        let secs = (self.ended? - self.first_token?).as_secs_f64();
        (n > 1 && secs > 0.0).then(|| (n - 1) as f64 / secs)
    }
}

/// What the event loop must do after an update.
#[derive(Debug, PartialEq)]
pub enum Action {
    None,
    /// Send this conversation to the model.
    Send(Vec<Message>),
    /// Stop the running reply (drop its stream).
    Stop,
    /// Fetch the model list again.
    RefreshModels,
    Quit,
}

pub struct App {
    pub entries: Vec<Entry>,
    pub input: String,
    /// Cursor, a byte offset into `input`.
    pub cursor: usize,
    history: Vec<String>,
    history_pos: Option<usize>,
    pub models: Vec<Model>,
    pub model: Option<String>,
    pub node: String,
    pub show_thinking: bool,
    /// Rows scrolled up from the bottom; 0 follows the reply.
    pub scroll: usize,
    /// Rows in the transcript view, set by the view (for paging).
    pub page: usize,
    splitter: ThinkSplitter,
    /// The node is up and serving.
    pub serving: Option<bool>,
}

const HELP: &str = "Enter sends · Alt+Enter or Ctrl+J: new line · Esc stops a reply · Ctrl+T shows thinking · \
PgUp/PgDn scroll · Ctrl+C clears or quits · Ctrl+D quits\n\
/model [number or name] picks a model · /models lists them again · /clear starts over · /thinking · /help · /quit";

impl App {
    pub fn new(node: String, model: Option<String>) -> Self {
        App {
            entries: Vec::new(),
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_pos: None,
            models: Vec::new(),
            model,
            node,
            show_thinking: false,
            scroll: 0,
            page: 20,
            splitter: ThinkSplitter::new(),
            serving: None,
        }
    }

    pub fn notice(&mut self, s: impl Into<String>) {
        self.entries.push(Entry::Notice(s.into()));
    }

    pub fn error(&mut self, s: impl Into<String>) {
        self.entries.push(Entry::Error(s.into()));
    }

    pub fn live(&self) -> bool {
        matches!(self.entries.last(), Some(Entry::Assistant(r)) if r.live)
    }

    fn live_reply(&mut self) -> Option<&mut Reply> {
        match self.entries.last_mut() {
            Some(Entry::Assistant(r)) if r.live => Some(r),
            _ => None,
        }
    }

    /// The model list arrived. Picks the model when that is unambiguous.
    pub fn set_models(&mut self, models: Vec<Model>, announce: bool) {
        self.models = models;
        if self.models.is_empty() {
            self.error("The node serves no models yet. Deploy one (saarlet deploy …), then type /models.");
            return;
        }
        if let Some(m) = &self.model {
            if self.models.iter().any(|x| &x.id == m) {
                if announce {
                    self.list_models();
                }
                return;
            }
            let m = m.clone();
            self.model = None;
            self.error(format!("The node does not serve the model '{m}'."));
        }
        if self.models.len() == 1 {
            self.model = Some(self.models[0].id.clone());
            self.notice(format!("Using {}, the only model the node serves.", self.models[0].id));
        } else {
            self.list_models();
            self.notice("Pick one with /model and its number or name.");
        }
    }

    fn list_models(&mut self) {
        let lines: Vec<String> = self
            .models
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let mark = if Some(&m.id) == self.model.as_ref() { "  (in use)" } else { "" };
                format!("  {}. {}{}", i + 1, m.id, mark)
            })
            .collect();
        self.notice(format!("Models on this node:\n{}", lines.join("\n")));
    }

    /// The conversation as the model sees it: earlier turns' answers without their thinking. A turn
    /// whose reply failed or is empty is left out.
    pub fn conversation(&self) -> Vec<Message> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if let Entry::User(u) = &self.entries[i] {
                let reply = self.entries[i + 1..].iter().find_map(|e| match e {
                    Entry::Assistant(r) => Some(r),
                    Entry::User(_) => Some(&EMPTY),
                    _ => None,
                });
                match reply {
                    Some(r) if r.live => {}
                    Some(r) if !r.text.trim().is_empty() => {
                        out.push(Message::new(Role::User, u.clone()));
                        out.push(Message::new(Role::Assistant, r.text.clone()));
                    }
                    Some(_) => {}
                    None => out.push(Message::new(Role::User, u.clone())),
                }
            }
            i += 1;
        }
        out
    }

    // ------------------------------------------------------------------ stream events

    pub fn on_chat(&mut self, ev: ChatEvent) {
        let now = Instant::now();
        let mut pieces = Vec::new();
        if let ChatEvent::Delta(t) = &ev {
            pieces = self.splitter.push(t);
        }
        let in_thinking = self.splitter.thinking();
        let Some(r) = self.live_reply() else { return };
        match ev {
            ChatEvent::Delta(_) => {
                r.first_token.get_or_insert(now);
                apply(r, pieces, now);
                r.in_thinking = in_thinking;
            }
            ChatEvent::Finish(f) => r.finish = Some(f),
            ChatEvent::Usage(u) => r.usage = Some(u),
        }
    }

    /// The reply ended: normally, stopped, or with an error.
    pub fn on_end(&mut self, error: Option<String>, stopped: bool) {
        let pieces = self.splitter.finish();
        let now = Instant::now();
        if let Some(r) = self.live_reply() {
            apply(r, pieces, now);
            r.live = false;
            r.in_thinking = false;
            r.ended = Some(now);
            r.stopped = stopped;
            r.error = error;
        }
    }

    // ------------------------------------------------------------------ keys

    pub fn on_paste(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        self.input.insert_str(self.cursor, &s);
        self.cursor += s.len();
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Action {
        // Windows reports releases too.
        if k.kind == KeyEventKind::Release {
            return Action::None;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Esc => {
                if self.live() {
                    return Action::Stop;
                }
            }
            KeyCode::Char('c') if ctrl => {
                if self.live() {
                    return Action::Stop;
                }
                if self.input.is_empty() {
                    return Action::Quit;
                }
                self.input.clear();
                self.cursor = 0;
            }
            KeyCode::Char('d') if ctrl => {
                if self.input.is_empty() {
                    return if self.live() { Action::Stop } else { Action::Quit };
                }
                self.delete_forward();
            }
            KeyCode::Char('t') if ctrl => self.show_thinking = !self.show_thinking,
            KeyCode::Char('j') if ctrl => self.insert("\n"),
            KeyCode::Enter if alt || shift => self.insert("\n"),
            KeyCode::Enter => return self.submit(),
            KeyCode::Char('a') if ctrl => self.cursor = self.line_start(),
            KeyCode::Char('e') if ctrl => self.cursor = self.line_end(),
            KeyCode::Char('u') if ctrl => {
                let s = self.line_start();
                self.input.drain(s..self.cursor);
                self.cursor = s;
            }
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Char('l') if ctrl => self.scroll = 0,
            KeyCode::Char(c) if !ctrl => {
                let mut b = [0u8; 4];
                self.insert(c.encode_utf8(&mut b));
            }
            KeyCode::Backspace if alt || ctrl => self.delete_word(),
            KeyCode::Backspace => {
                if let Some(p) = prev(&self.input, self.cursor) {
                    self.input.drain(p..self.cursor);
                    self.cursor = p;
                }
            }
            KeyCode::Delete => self.delete_forward(),
            KeyCode::Left => self.cursor = prev(&self.input, self.cursor).unwrap_or(0),
            KeyCode::Right => self.cursor = next(&self.input, self.cursor).unwrap_or(self.input.len()),
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            KeyCode::Up if shift => self.scroll += 1,
            KeyCode::Down if shift => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Up => {
                if !self.move_line(-1) {
                    self.history_step(-1);
                }
            }
            KeyCode::Down => {
                if !self.move_line(1) {
                    self.history_step(1);
                }
            }
            KeyCode::PageUp => self.scroll += (self.page / 2).max(1),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub((self.page / 2).max(1)),
            _ => {}
        }
        Action::None
    }

    fn insert(&mut self, s: &str) {
        self.input.insert_str(self.cursor, s);
        self.cursor += s.len();
        self.history_pos = None;
    }

    fn delete_forward(&mut self) {
        if let Some(n) = next(&self.input, self.cursor) {
            self.input.drain(self.cursor..n);
        }
    }

    fn delete_word(&mut self) {
        let before = &self.input[..self.cursor];
        let trimmed = before.trim_end_matches(|c: char| c.is_whitespace());
        let start = trimmed.rfind(|c: char| c.is_whitespace()).map(|p| p + 1).unwrap_or(0);
        self.input.drain(start..self.cursor);
        self.cursor = start;
    }

    fn line_start(&self) -> usize {
        self.input[..self.cursor].rfind('\n').map(|p| p + 1).unwrap_or(0)
    }

    fn line_end(&self) -> usize {
        self.input[self.cursor..].find('\n').map(|p| self.cursor + p).unwrap_or(self.input.len())
    }

    /// Moves the cursor a line up or down in a multi-line input; false at the first/last line.
    fn move_line(&mut self, dir: i32) -> bool {
        let start = self.line_start();
        let col = self.input[start..self.cursor].chars().count();
        let target_start = if dir < 0 {
            if start == 0 {
                return false;
            }
            self.input[..start - 1].rfind('\n').map(|p| p + 1).unwrap_or(0)
        } else {
            let end = self.line_end();
            if end == self.input.len() {
                return false;
            }
            end + 1
        };
        let line_end = self.input[target_start..].find('\n').map(|p| target_start + p).unwrap_or(self.input.len());
        self.cursor = self.input[target_start..line_end]
            .char_indices()
            .nth(col)
            .map(|(i, _)| target_start + i)
            .unwrap_or(line_end);
        true
    }

    fn history_step(&mut self, dir: i32) {
        if self.history.is_empty() {
            return;
        }
        let pos = match (self.history_pos, dir) {
            (None, -1) => self.history.len() - 1,
            (None, _) => return,
            (Some(0), -1) => 0,
            (Some(p), -1) => p - 1,
            (Some(p), _) if p + 1 >= self.history.len() => {
                self.history_pos = None;
                self.input.clear();
                self.cursor = 0;
                return;
            }
            (Some(p), _) => p + 1,
        };
        self.history_pos = Some(pos);
        self.input = self.history[pos].clone();
        self.cursor = self.input.len();
    }

    fn submit(&mut self) -> Action {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return Action::None;
        }
        if self.live() {
            self.notice("A reply is still running: wait for it, or press Esc to stop it.");
            return Action::None;
        }
        if self.history.last() != Some(&text) {
            self.history.push(text.clone());
        }
        self.history_pos = None;
        self.input.clear();
        self.cursor = 0;
        self.scroll = 0;
        if let Some(cmd) = text.strip_prefix('/') {
            return self.command(cmd.trim());
        }
        let Some(model) = self.model.clone() else {
            self.entries.push(Entry::User(text));
            self.error(if self.models.is_empty() {
                "No model to send to yet: the node serves none, or has not answered. Type /models to ask again."
            } else {
                "Pick a model first: /model and its number or name."
            });
            return Action::None;
        };
        let _ = model;
        self.entries.push(Entry::User(text));
        let conv = self.conversation();
        self.splitter = ThinkSplitter::new();
        self.entries.push(Entry::Assistant(Reply { live: true, started: Some(Instant::now()), ..Default::default() }));
        Action::Send(conv)
    }

    fn command(&mut self, cmd: &str) -> Action {
        let (name, arg) = cmd.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((cmd, ""));
        match name {
            "help" | "?" => self.notice(HELP),
            "quit" | "exit" | "q" => return Action::Quit,
            "clear" | "new" => {
                self.entries.clear();
                self.notice("New conversation.");
            }
            "thinking" => {
                self.show_thinking = !self.show_thinking;
                self.notice(if self.show_thinking { "Thinking is shown." } else { "Thinking is hidden." });
            }
            "models" => {
                self.notice("Asking the node for its models…");
                return Action::RefreshModels;
            }
            "model" if arg.is_empty() => {
                if self.models.is_empty() {
                    self.notice("No models known yet; type /models.");
                } else {
                    self.list_models();
                }
            }
            "model" => {
                let pick = arg
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| self.models.get(i))
                    .or_else(|| self.models.iter().find(|m| m.id == arg))
                    .map(|m| m.id.clone());
                match pick {
                    Some(id) => {
                        self.notice(format!("Using {id}."));
                        self.model = Some(id);
                    }
                    None => self.error(format!("No model '{arg}' here; /model lists them.")),
                }
            }
            _ => self.error(format!("Unknown command /{name}; /help lists them.")),
        }
        Action::None
    }
}

static EMPTY: Reply = Reply {
    text: String::new(),
    thinking: String::new(),
    live: false,
    in_thinking: false,
    started: None,
    first_token: None,
    thinking_ended: None,
    ended: None,
    finish: None,
    usage: None,
    stopped: false,
    error: None,
};

fn apply(r: &mut Reply, pieces: Vec<Piece>, now: Instant) {
    for p in pieces {
        match p {
            Piece::Text(t) => {
                if !r.thinking.is_empty() && r.thinking_ended.is_none() {
                    r.thinking_ended = Some(now);
                }
                r.text.push_str(&t)
            }
            Piece::Thinking(t) => r.thinking.push_str(&t),
            Piece::WasThinking => {
                let t = std::mem::take(&mut r.text);
                r.thinking = t + &r.thinking;
                r.thinking_ended = Some(now);
            }
        }
    }
}

fn prev(s: &str, i: usize) -> Option<usize> {
    s[..i].char_indices().next_back().map(|(p, _)| p)
}

fn next(s: &str, i: usize) -> Option<usize> {
    s[i..].chars().next().map(|c| i + c.len_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEventState;

    fn key(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent { code, modifiers: m, kind: KeyEventKind::Press, state: KeyEventState::NONE }
    }

    fn typed(a: &mut App, s: &str) {
        for c in s.chars() {
            a.on_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn models(ids: &[&str]) -> Vec<Model> {
        ids.iter().map(|i| Model { id: i.to_string(), owned_by: None }).collect()
    }

    #[test]
    fn one_model_is_picked_several_are_listed() {
        let mut a = App::new("n".into(), None);
        a.set_models(models(&["qwen"]), false);
        assert_eq!(a.model.as_deref(), Some("qwen"));

        let mut a = App::new("n".into(), None);
        a.set_models(models(&["embed", "qwen"]), false);
        assert_eq!(a.model, None);
        typed(&mut a, "hello");
        assert_eq!(a.on_key(key(KeyCode::Enter, KeyModifiers::NONE)), Action::None);
        assert!(matches!(a.entries.last(), Some(Entry::Error(e)) if e.contains("Pick a model")));
        typed(&mut a, "/model 2");
        a.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(a.model.as_deref(), Some("qwen"));
    }

    #[test]
    fn a_turn_and_its_thinking() {
        let mut a = App::new("n".into(), Some("m".into()));
        a.set_models(models(&["m"]), false);
        typed(&mut a, "2+2?");
        let Action::Send(conv) = a.on_key(key(KeyCode::Enter, KeyModifiers::NONE)) else { panic!() };
        assert_eq!(conv, vec![Message::new(Role::User, "2+2?")]);
        assert!(a.live());
        for d in ["<think>add", "ing</think>\n\n", "4"] {
            a.on_chat(ChatEvent::Delta(d.into()));
        }
        a.on_chat(ChatEvent::Finish("stop".into()));
        a.on_end(None, false);
        let Some(Entry::Assistant(r)) = a.entries.last() else { panic!() };
        assert_eq!((r.thinking.as_str(), r.text.as_str()), ("adding", "4"));
        assert!(!a.live());

        typed(&mut a, "and 3+3?");
        let Action::Send(conv) = a.on_key(key(KeyCode::Enter, KeyModifiers::NONE)) else { panic!() };
        assert_eq!(
            conv,
            vec![
                Message::new(Role::User, "2+2?"),
                Message::new(Role::Assistant, "4"),
                Message::new(Role::User, "and 3+3?")
            ]
        );
    }

    #[test]
    fn esc_stops_and_a_failed_turn_is_not_sent_again() {
        let mut a = App::new("n".into(), Some("m".into()));
        a.set_models(models(&["m"]), false);
        typed(&mut a, "first");
        a.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(a.on_key(key(KeyCode::Esc, KeyModifiers::NONE)), Action::Stop);
        a.on_end(None, true);
        typed(&mut a, "second");
        let Action::Send(conv) = a.on_key(key(KeyCode::Enter, KeyModifiers::NONE)) else { panic!() };
        assert_eq!(conv, vec![Message::new(Role::User, "second")]);
    }

    #[test]
    fn editing_keys() {
        let mut a = App::new("n".into(), None);
        typed(&mut a, "héllo wörld");
        a.on_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(a.input, "héllo ");
        a.on_key(key(KeyCode::Left, KeyModifiers::NONE));
        a.on_key(key(KeyCode::Left, KeyModifiers::NONE));
        a.on_key(key(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(a.input, "hélo ");
        a.on_key(key(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(a.input, "hél\no ");
        // Releases (Windows) do nothing.
        a.on_key(KeyEvent { kind: KeyEventKind::Release, ..key(KeyCode::Char('x'), KeyModifiers::NONE) });
        assert_eq!(a.input, "hél\no ");
        a.on_paste("a\r\nb");
        assert_eq!(a.input, "hél\na\nbo ");
    }

    #[test]
    fn ctrl_c_clears_then_quits() {
        let mut a = App::new("n".into(), None);
        typed(&mut a, "x");
        assert_eq!(a.on_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::None);
        assert!(a.input.is_empty());
        assert_eq!(a.on_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::Quit);
    }
}

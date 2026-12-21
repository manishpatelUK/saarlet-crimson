//! The interface's state and what keys and agent events do to it. No terminal here: tests drive it.

use std::time::{Duration, Instant};

use crimson_agent::{AgentEvent, Approval, ApprovalRequest, TodoItem};
use crimson_api::{Model, Usage};
use crimson_tools::{Effect, FileChange, Mode};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// One item of the transcript.
#[derive(Debug, Clone)]
pub enum Entry {
    User(String),
    Assistant(Reply),
    Tool(ToolLine),
    /// Information from Crimson (dim).
    Notice(String),
    Error(String),
    /// The agent's plan (the latest replaces the earlier one in place).
    Plan(Vec<TodoItem>),
    /// The codemaster's advice: who, about what, the advice.
    Advice(String, String, String),
}

/// A model reply, as it streams and after.
#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub agent: String,
    pub text: String,
    pub thinking: String,
    pub live: bool,
    pub in_thinking: bool,
    pub started: Option<Instant>,
    pub first_token: Option<Instant>,
    pub thinking_ended: Option<Instant>,
    pub ended: Option<Instant>,
    pub usage: Option<Usage>,
}

impl Reply {
    pub fn thought_for(&self) -> Option<Duration> {
        let start = self.first_token?;
        Some(self.thinking_ended.or(self.ended).unwrap_or_else(Instant::now) - start)
    }

    pub fn tokens_per_second(&self) -> Option<f64> {
        let n = self.usage?.completion_tokens;
        let secs = (self.ended? - self.first_token?).as_secs_f64();
        (n > 1 && secs > 0.0).then(|| (n - 1) as f64 / secs)
    }
}

/// A tool call in the transcript: one line, updated when it finishes.
#[derive(Debug, Clone)]
pub struct ToolLine {
    pub id: String,
    pub title: String,
    pub summary: Option<String>,
    pub error: bool,
    pub started: Instant,
}

/// A file changed in this session: as it was before the session's first change, and now.
#[derive(Debug, Clone)]
pub struct FileState {
    pub rel: String,
    pub path: std::path::PathBuf,
    pub original: Option<String>,
    pub current: Option<String>,
}

impl FileState {
    pub fn counts(&self) -> (usize, usize) {
        crimson_tools::diff::counts(self.original.as_deref().unwrap_or(""), self.current.as_deref().unwrap_or(""))
    }
}

/// A decision the user is being asked for.
#[derive(Debug)]
pub struct Pending {
    pub request: ApprovalRequest,
    /// Typing a reason for "no".
    pub reason: Option<String>,
    pub scroll: usize,
}

/// A full-screen view over the transcript.
#[derive(Debug, Clone)]
pub enum Overlay {
    /// The session's changes as a diff.
    Diff { text: String, scroll: usize },
}

/// What the event loop must do after an update.
#[derive(Debug, PartialEq)]
pub enum Action {
    None,
    /// Run a turn with this prompt.
    Send(String),
    Stop,
    RefreshModels,
    Undo,
    /// The model changed (the agent must use it).
    Model(String),
    /// The permission mode changed.
    Mode(Mode),
    /// Approve the project's permissions file as it is now.
    Trust,
    /// Show the edit queue.
    Edits,
    /// `/codemaster [on|off|allow|last]`.
    Codemaster(String),
    /// Have the codemaster review the session's changes.
    Review,
    /// List the notes in memory.
    Memory,
    /// Delete a note by its title.
    Forget(String),
    Quit,
}

pub struct App {
    pub entries: Vec<Entry>,
    pub input: String,
    pub cursor: usize,
    history: Vec<String>,
    history_pos: Option<usize>,
    pub models: Vec<Model>,
    pub model: Option<String>,
    pub node: String,
    pub show_thinking: bool,
    pub scroll: usize,
    pub page: usize,
    pub serving: Option<bool>,
    /// A turn is running.
    pub busy: bool,
    pub mode: Mode,
    pub files: Vec<FileState>,
    pub pending: Option<Pending>,
    /// Approval requests waiting behind `pending` (several agents can ask at once).
    pub waiting: std::collections::VecDeque<ApprovalRequest>,
    /// Running subagents: id, role, what it is doing.
    pub agents: Vec<(String, String, String)>,
    /// Open edit requests.
    pub edits_open: usize,
    /// The codemaster's status-line label while it is on.
    pub codemaster: Option<String>,
    pub overlay: Option<Overlay>,
    /// Tokens in the conversation (from the node), and the model's window.
    pub context: (u64, usize),
}

const HELP: &str = "Enter sends · Alt+Enter or Ctrl+J: new line · Esc stops · Ctrl+T shows thinking · Ctrl+O shows the changes · \
Shift+Tab changes the mode · PgUp/PgDn scroll · Ctrl+C clears or quits · Ctrl+D quits\n\
/model [number or name] · /models · /mode [ask|auto-edit|auto] · /diff · /undo · /edits · /review · /codemaster [on|off|allow|last] · /memory · /remember <fact> · /forget <title> · /trust · /clear · /thinking · /help · /quit";

impl App {
    pub fn new(node: String, model: Option<String>, mode: Mode, context_limit: usize) -> Self {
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
            serving: None,
            busy: false,
            mode,
            files: Vec::new(),
            pending: None,
            waiting: Default::default(),
            agents: Vec::new(),
            edits_open: 0,
            codemaster: None,
            overlay: None,
            context: (0, context_limit),
        }
    }

    pub fn notice(&mut self, s: impl Into<String>) {
        self.entries.push(Entry::Notice(s.into()));
    }

    pub fn error(&mut self, s: impl Into<String>) {
        self.entries.push(Entry::Error(s.into()));
    }

    fn live_reply(&mut self, agent: &str) -> Option<&mut Reply> {
        self.entries.iter_mut().rev().find_map(|e| match e {
            Entry::Assistant(r) if r.live && r.agent == agent => Some(r),
            _ => None,
        })
    }

    pub fn set_models(&mut self, models: Vec<Model>, announce: bool) -> Option<String> {
        self.models = models;
        if self.models.is_empty() {
            self.error("The node serves no models yet. Deploy one (saarlet deploy …), then type /models.");
            return None;
        }
        if let Some(m) = &self.model {
            if self.models.iter().any(|x| &x.id == m) {
                if announce {
                    self.list_models();
                }
                return None;
            }
            let m = m.clone();
            self.model = None;
            self.error(format!("The node does not serve the model '{m}'."));
        }
        if self.models.len() == 1 {
            let id = self.models[0].id.clone();
            self.notice(format!("Using {id}, the only model the node serves."));
            self.model = Some(id.clone());
            Some(id)
        } else {
            self.list_models();
            self.notice("Pick one with /model and its number or name.");
            None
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

    /// Shows a resumed session's earlier conversation.
    pub fn history(&mut self, events: &[crimson_session::Event], agent: &str) {
        use crimson_api::Role;
        use crimson_session::Event as E;
        let mut n = 0;
        for ev in events {
            match ev {
                E::User { agent: a, text, .. } if a == agent => {
                    self.entries.push(Entry::User(text.clone()));
                    n += 1;
                }
                E::Message { agent: a, message, thinking } if a == agent => match message.role {
                    Role::Assistant => {
                        if !message.content.is_empty() || thinking.is_some() {
                            self.entries.push(Entry::Assistant(Reply {
                                agent: a.clone(),
                                text: message.content.clone(),
                                thinking: thinking.clone().unwrap_or_default(),
                                ..Default::default()
                            }));
                        }
                        for c in &message.tool_calls {
                            self.entries.push(Entry::Tool(ToolLine {
                                id: c.id.clone(),
                                title: crimson_tools::tools::title_of(&c.name, &c.arguments),
                                summary: None,
                                error: false,
                                started: Instant::now(),
                            }));
                        }
                    }
                    Role::Tool => {
                        let id = message.tool_call_id.clone().unwrap_or_default();
                        let bad = message.content.starts_with("Error:") || message.content.starts_with("Not ");
                        if let Some(Entry::Tool(t)) =
                            self.entries.iter_mut().rev().find(|e| matches!(e, Entry::Tool(t) if t.id == id))
                        {
                            t.summary = Some(if bad {
                                crimson_tools::shorten::line(message.content.lines().next().unwrap_or(""), 160)
                            } else {
                                t.title.clone()
                            });
                            t.error = bad;
                        }
                    }
                    _ => {}
                },
                E::Compacted { agent: a, .. } if a == agent => {
                    self.notice("(The conversation before this point was summarised for the model.)")
                }
                E::Undo { turn, files } => self.notice(format!("Undid turn {turn}: restored {}.", files.join(", "))),
                _ => {}
            }
        }
        // Calls the session ended before answering.
        for e in self.entries.iter_mut() {
            if let Entry::Tool(t) = e
                && t.summary.is_none()
            {
                t.summary = Some(format!("{} (not run: the session ended)", t.title));
                t.error = true;
            }
        }
        if n > 0 {
            self.notice(format!("Resumed: {n} earlier request{} above.", if n == 1 { "" } else { "s" }));
        }
    }

    // ------------------------------------------------------------------ agent events

    pub fn on_agent(&mut self, ev: AgentEvent) {
        let now = Instant::now();
        // A subagent's own replies are not shown; its status line says what it is doing.
        let sub = |a: &str| a != "lead";
        match &ev {
            AgentEvent::Text { agent, .. } | AgentEvent::Reply { agent } if sub(agent) => {
                return self.agent_doing(agent, "writing");
            }
            AgentEvent::Thinking { agent, .. } | AgentEvent::WasThinking { agent } if sub(agent) => {
                return self.agent_doing(agent, "thinking");
            }
            AgentEvent::Usage { agent, .. } | AgentEvent::Todo { agent, .. } if sub(agent) => return,
            _ => {}
        }
        match ev {
            AgentEvent::AgentStart { agent, role, task } => {
                self.agents.push((agent, role, crimson_tools::shorten::line(task.lines().next().unwrap_or(""), 80)));
            }
            AgentEvent::AgentDone { agent, .. } => self.agents.retain(|a| a.0 != agent),
            AgentEvent::Edits { open } => self.edits_open = open,
            AgentEvent::Advice { from, about, text } => self.entries.push(Entry::Advice(from, about.to_string(), text)),
            AgentEvent::ToolStart { agent, id, title } if sub(&agent) => {
                self.agent_doing(&agent, &title);
                self.entries.push(Entry::Tool(ToolLine {
                    id,
                    title: format!("{agent} · {title}"),
                    summary: None,
                    error: false,
                    started: now,
                }));
            }
            AgentEvent::ToolDone { agent, id, summary, error, change } if sub(&agent) => {
                if let Some(Entry::Tool(t)) = self
                    .entries
                    .iter_mut()
                    .rev()
                    .find(|e| matches!(e, Entry::Tool(t) if t.id == id && t.summary.is_none()))
                {
                    t.summary = Some(format!("{agent} · {summary}"));
                    t.error = error;
                }
                if let Some(c) = change {
                    self.record_change(&c);
                }
            }
            AgentEvent::Reply { agent } => {
                self.finish_replies(now);
                self.entries.push(Entry::Assistant(Reply {
                    agent,
                    live: true,
                    started: Some(now),
                    ..Default::default()
                }));
            }
            AgentEvent::Text { agent, delta } => {
                if let Some(r) = self.live_reply(&agent) {
                    r.first_token.get_or_insert(now);
                    if r.in_thinking {
                        r.in_thinking = false;
                        r.thinking_ended = Some(now);
                    }
                    r.text.push_str(&delta);
                }
            }
            AgentEvent::Thinking { agent, delta } => {
                if let Some(r) = self.live_reply(&agent) {
                    r.first_token.get_or_insert(now);
                    r.in_thinking = true;
                    r.thinking.push_str(&delta);
                }
            }
            AgentEvent::WasThinking { agent } => {
                if let Some(r) = self.live_reply(&agent) {
                    r.thinking = std::mem::take(&mut r.text) + &r.thinking;
                    r.in_thinking = false;
                    r.thinking_ended = Some(now);
                }
            }
            AgentEvent::Usage { agent, usage } => {
                self.context.0 = usage.prompt_tokens + usage.completion_tokens;
                if let Some(r) = self.live_reply(&agent) {
                    r.usage = Some(usage);
                }
            }
            AgentEvent::ToolStart { id, title, .. } => {
                self.finish_replies(now);
                self.entries.push(Entry::Tool(ToolLine { id, title, summary: None, error: false, started: now }));
            }
            AgentEvent::ToolDone { id, summary, error, change, .. } => {
                if let Some(Entry::Tool(t)) = self
                    .entries
                    .iter_mut()
                    .rev()
                    .find(|e| matches!(e, Entry::Tool(t) if t.id == id && t.summary.is_none()))
                {
                    t.summary = Some(summary);
                    t.error = error;
                }
                if let Some(c) = change {
                    self.record_change(&c);
                }
            }
            AgentEvent::Approval(request) => {
                self.finish_replies(now);
                if self.pending.is_some() {
                    self.waiting.push_back(request);
                } else {
                    self.pending = Some(Pending { request, reason: None, scroll: 0 });
                }
            }
            AgentEvent::Notice { text, .. } => self.notice(text),
            AgentEvent::Todo { items, .. } => {
                if let Some(i) = self.entries.iter().rposition(|e| matches!(e, Entry::Plan(_)))
                    && i + 6 >= self.entries.len()
                {
                    self.entries[i] = Entry::Plan(items);
                } else {
                    self.entries.push(Entry::Plan(items));
                }
            }
        }
    }

    fn agent_doing(&mut self, agent: &str, what: &str) {
        if let Some(a) = self.agents.iter_mut().find(|a| a.0 == agent) {
            a.2 = what.to_string();
        }
    }

    fn finish_replies(&mut self, now: Instant) {
        for e in self.entries.iter_mut() {
            if let Entry::Assistant(r) = e
                && r.live
            {
                r.live = false;
                r.in_thinking = false;
                r.ended = Some(now);
            }
        }
        // A reply that turned out to be only tool calls leaves nothing to show.
        self.entries
            .retain(|e| !matches!(e, Entry::Assistant(r) if !r.live && r.text.is_empty() && r.thinking.is_empty()));
    }

    fn record_change(&mut self, c: &FileChange) {
        match self.files.iter_mut().find(|f| f.rel == c.rel) {
            Some(f) => f.current = Some(c.after.clone()),
            None => self.files.push(FileState {
                rel: c.rel.clone(),
                path: c.path.clone(),
                original: c.before.clone(),
                current: Some(c.after.clone()),
            }),
        }
    }

    /// After an undo: the files as they are on disk now.
    pub fn reread(&mut self, rels: &[String]) {
        for f in self.files.iter_mut().filter(|f| rels.contains(&f.rel)) {
            f.current = std::fs::read_to_string(&f.path).ok();
        }
        self.files.retain(|f| f.original != f.current);
    }

    /// The turn ended.
    pub fn on_turn_end(&mut self, end: &crimson_agent::TurnEnd) {
        self.finish_replies(Instant::now());
        self.busy = false;
        self.pending = None;
        self.waiting.clear();
        self.agents.clear();
        match end {
            crimson_agent::TurnEnd::Done(_) => {}
            crimson_agent::TurnEnd::Stopped => self.notice("Stopped."),
            crimson_agent::TurnEnd::Failed(e) => {
                let hint =
                    if e.contains("tool-call format") { " Pick a model that can call tools with /model." } else { "" };
                self.error(format!("{e}{hint}"));
            }
            crimson_agent::TurnEnd::RoundLimit => self.error("Stopped: too many tool calls without an answer."),
        }
    }

    /// The whole session's changes as one diff.
    pub fn diff_text(&self) -> String {
        if self.files.is_empty() {
            return "No files changed in this session.".into();
        }
        self.files
            .iter()
            .map(|f| match &f.current {
                Some(cur) => crimson_tools::diff::unified(&f.rel, f.original.as_deref(), cur),
                None => format!("--- a/{}\n+++ /dev/null\n(deleted)\n", f.rel),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    // ------------------------------------------------------------------ keys

    pub fn on_paste(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        if let Some(p) = &mut self.pending {
            if let Some(r) = &mut p.reason {
                r.push_str(&s.replace('\n', " "));
            }
            return;
        }
        self.input.insert_str(self.cursor, &s);
        self.cursor += s.len();
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Action {
        if k.kind == KeyEventKind::Release {
            return Action::None;
        }
        if self.pending.is_some() {
            return self.approval_key(k);
        }
        if self.overlay.is_some() {
            return self.overlay_key(k);
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Esc if self.busy => return Action::Stop,
            KeyCode::Esc => {}
            KeyCode::Char('c') if ctrl => {
                if self.busy {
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
                    return Action::Quit;
                }
                self.delete_forward();
            }
            KeyCode::Char('t') if ctrl => self.show_thinking = !self.show_thinking,
            KeyCode::Char('o') if ctrl => self.overlay = Some(Overlay::Diff { text: self.diff_text(), scroll: 0 }),
            KeyCode::BackTab => {
                self.mode = self.mode.next();
                return Action::Mode(self.mode);
            }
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

    fn approval_key(&mut self, k: KeyEvent) -> Action {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let p = self.pending.as_mut().expect("pending");
        if let Some(reason) = &mut p.reason {
            match k.code {
                KeyCode::Enter => {
                    let r = reason.trim().to_string();
                    self.answer(Approval::No(if r.is_empty() { None } else { Some(r) }));
                }
                KeyCode::Esc => p.reason = None,
                KeyCode::Backspace => {
                    reason.pop();
                }
                KeyCode::Char(c) if !ctrl => reason.push(c),
                _ => {}
            }
            return Action::None;
        }
        match k.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.answer(Approval::Once),
            KeyCode::Char('a') | KeyCode::Char('A') => self.answer(Approval::Always),
            KeyCode::Char('n') | KeyCode::Char('N') => p.reason = Some(String::new()),
            KeyCode::Esc => self.answer(Approval::No(None)),
            KeyCode::Char('c') if ctrl => return Action::Stop,
            KeyCode::PageUp | KeyCode::Up => {
                p.scroll = p.scroll.saturating_sub(if k.code == KeyCode::Up { 1 } else { 10 })
            }
            KeyCode::PageDown | KeyCode::Down => p.scroll += if k.code == KeyCode::Down { 1 } else { 10 },
            KeyCode::BackTab => {
                // Changing the mode answers this request too, when the new mode allows it.
                self.mode = self.mode.next();
                let mode = self.mode;
                let allows = match &self.pending.as_ref().unwrap().request.effect {
                    Effect::Change(_) => mode != Mode::Ask,
                    _ => false,
                };
                if allows {
                    self.answer(Approval::Once);
                }
                return Action::Mode(mode);
            }
            _ => {}
        }
        Action::None
    }

    fn answer(&mut self, a: Approval) {
        if let Some(p) = self.pending.take() {
            let title = p.request.title.clone();
            let _ = p.request.reply.send(a.clone());
            if let Approval::No(_) = a {
                self.notice(format!("Declined: {title}"));
            }
        }
        // The next request waiting, skipping any whose agent stopped waiting.
        while let Some(r) = self.waiting.pop_front() {
            if !r.reply.is_closed() {
                self.pending = Some(Pending { request: r, reason: None, scroll: 0 });
                break;
            }
        }
    }

    fn overlay_key(&mut self, k: KeyEvent) -> Action {
        let Some(Overlay::Diff { scroll, .. }) = &mut self.overlay else { return Action::None };
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => self.overlay = None,
            KeyCode::Char('o') if k.modifiers.contains(KeyModifiers::CONTROL) => self.overlay = None,
            KeyCode::Up => *scroll = scroll.saturating_sub(1),
            KeyCode::Down => *scroll += 1,
            KeyCode::PageUp => *scroll = scroll.saturating_sub(self.page.max(2) - 1),
            KeyCode::PageDown | KeyCode::Char(' ') => *scroll += self.page.max(2) - 1,
            KeyCode::Home => *scroll = 0,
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
        if self.busy {
            self.input = text;
            self.cursor = self.input.len();
            self.notice("Crimson is still working: wait for it, or press Esc to stop it.");
            return Action::None;
        }
        if self.model.is_none() {
            self.entries.push(Entry::User(text));
            self.error(if self.models.is_empty() {
                "No model to send to yet: the node serves none, or has not answered. Type /models to ask again."
            } else {
                "Pick a model first: /model and its number or name."
            });
            return Action::None;
        }
        self.entries.push(Entry::User(text.clone()));
        self.busy = true;
        Action::Send(text)
    }

    fn command(&mut self, cmd: &str) -> Action {
        let (name, arg) = cmd.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((cmd, ""));
        match name {
            "help" | "?" => self.notice(HELP),
            "quit" | "exit" | "q" => return Action::Quit,
            "clear" => {
                self.entries.clear();
                self.notice("Cleared the screen (the conversation goes on; start crimson again for a new one).");
            }
            "thinking" => {
                self.show_thinking = !self.show_thinking;
                self.notice(if self.show_thinking { "Thinking is shown." } else { "Thinking is hidden." });
            }
            "diff" => self.overlay = Some(Overlay::Diff { text: self.diff_text(), scroll: 0 }),
            "undo" if self.busy => self.notice("Wait for the turn to end (or press Esc) before undoing."),
            "undo" => return Action::Undo,
            "trust" => return Action::Trust,
            "edits" => return Action::Edits,
            "codemaster" => return Action::Codemaster(arg.to_string()),
            "review" if self.busy => self.error("Wait for the current request, then /review."),
            "review" if self.files.is_empty() => self.error("No files changed in this session: nothing to review."),
            "review" => return Action::Review,
            "memory" => return Action::Memory,
            "forget" if arg.is_empty() => self.error("Say which note: /forget <its title> (/memory lists them)."),
            "forget" => return Action::Forget(arg.to_string()),
            "remember" if arg.is_empty() => self.error("Say what to remember: /remember <the fact>."),
            "remember" => {
                let text = format!(
                    "Remember this for later sessions (keep it with memory_write, then confirm in one line): {arg}"
                );
                if self.busy || self.model.is_none() {
                    self.error("Wait for the current request (or pick a model), then /remember again.");
                    return Action::None;
                }
                self.entries.push(Entry::User(format!("/remember {arg}")));
                self.busy = true;
                return Action::Send(text);
            }
            "mode" if arg.is_empty() => self.notice(format!(
                "Mode: {}. /mode ask, /mode auto-edit or /mode auto; Shift+Tab cycles.",
                self.mode.label()
            )),
            "mode" => match Mode::parse(arg) {
                Some(m) => {
                    self.mode = m;
                    return Action::Mode(m);
                }
                None => self.error("The modes are ask, auto-edit and auto."),
            },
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
                        self.model = Some(id.clone());
                        return Action::Model(id);
                    }
                    None => self.error(format!("No model '{arg}' here; /model lists them.")),
                }
            }
            _ => self.error(format!("Unknown command /{name}; /help lists them.")),
        }
        Action::None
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
    use tokio::sync::oneshot;

    fn key(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent { code, modifiers: m, kind: KeyEventKind::Press, state: KeyEventState::NONE }
    }

    fn typed(a: &mut App, s: &str) {
        for c in s.chars() {
            a.on_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn app() -> App {
        App::new("n".into(), Some("m".into()), Mode::Ask, 32768)
    }

    fn models(ids: &[&str]) -> Vec<Model> {
        ids.iter().map(|i| Model { id: i.to_string(), owned_by: None }).collect()
    }

    #[test]
    fn one_model_is_picked_several_are_listed() {
        let mut a = App::new("n".into(), None, Mode::Ask, 1000);
        assert_eq!(a.set_models(models(&["qwen"]), false), Some("qwen".into()));
        let mut a = App::new("n".into(), None, Mode::Ask, 1000);
        assert_eq!(a.set_models(models(&["embed", "qwen"]), false), None);
        typed(&mut a, "hello");
        assert_eq!(a.on_key(key(KeyCode::Enter, KeyModifiers::NONE)), Action::None);
        typed(&mut a, "/model 2");
        assert_eq!(a.on_key(key(KeyCode::Enter, KeyModifiers::NONE)), Action::Model("qwen".into()));
    }

    #[test]
    fn a_turn_with_tools() {
        let mut a = app();
        typed(&mut a, "fix it");
        assert_eq!(a.on_key(key(KeyCode::Enter, KeyModifiers::NONE)), Action::Send("fix it".into()));
        assert!(a.busy);
        let ag = || "lead".to_string();
        a.on_agent(AgentEvent::Reply { agent: ag() });
        a.on_agent(AgentEvent::Thinking { agent: ag(), delta: "look first".into() });
        a.on_agent(AgentEvent::ToolStart { agent: ag(), id: "1".into(), title: "read calc.py".into() });
        a.on_agent(AgentEvent::ToolDone {
            agent: ag(),
            id: "1".into(),
            summary: "read calc.py (2 lines)".into(),
            error: false,
            change: None,
        });
        let change = FileChange {
            path: "/p/calc.py".into(),
            rel: "calc.py".into(),
            before: Some("a\n".into()),
            after: "b\n".into(),
        };
        a.on_agent(AgentEvent::ToolStart { agent: ag(), id: "2".into(), title: "edit calc.py".into() });
        a.on_agent(AgentEvent::ToolDone {
            agent: ag(),
            id: "2".into(),
            summary: "edited".into(),
            error: false,
            change: Some(change),
        });
        a.on_agent(AgentEvent::Reply { agent: ag() });
        a.on_agent(AgentEvent::Text { agent: ag(), delta: "Fixed.".into() });
        a.on_turn_end(&crimson_agent::TurnEnd::Done("Fixed.".into()));
        assert!(!a.busy);
        assert_eq!(a.files.len(), 1);
        assert_eq!(a.files[0].counts(), (1, 1));
        let kinds: Vec<&str> = a
            .entries
            .iter()
            .map(|e| match e {
                Entry::User(_) => "user",
                Entry::Assistant(_) => "reply",
                Entry::Tool(_) => "tool",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["user", "reply", "tool", "tool", "reply"]);
        assert!(a.diff_text().contains("-a\n+b"));
    }

    #[test]
    fn approvals() {
        let mut a = app();
        let (tx, rx) = oneshot::channel();
        let effect = Effect::Command { command: "ls".into(), timeout: Duration::from_secs(1) };
        a.on_agent(AgentEvent::Approval(ApprovalRequest {
            agent: "lead".into(),
            title: "$ ls".into(),
            effect,
            why: None,
            reply: tx,
        }));
        // Typing goes to the approval, not the prompt.
        a.on_key(key(KeyCode::Char('n'), KeyModifiers::NONE));
        typed(&mut a, "not now");
        a.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(rx.blocking_recv().unwrap(), Approval::No(Some("not now".into())));
        assert!(a.pending.is_none() && a.input.is_empty());

        let (tx, rx) = oneshot::channel();
        let change = FileChange { path: "/p/x".into(), rel: "x".into(), before: None, after: "1\n".into() };
        a.on_agent(AgentEvent::Approval(ApprovalRequest {
            agent: "lead".into(),
            title: "create x".into(),
            effect: Effect::Change(change),
            why: None,
            reply: tx,
        }));
        // Shift+Tab to auto-edit allows the edit waiting for approval.
        assert_eq!(a.on_key(key(KeyCode::BackTab, KeyModifiers::SHIFT)), Action::Mode(Mode::AutoEdit));
        assert_eq!(rx.blocking_recv().unwrap(), Approval::Once);
    }

    #[test]
    fn editing_keys() {
        let mut a = app();
        typed(&mut a, "héllo wörld");
        a.on_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(a.input, "héllo ");
        a.on_key(key(KeyCode::Left, KeyModifiers::NONE));
        a.on_key(key(KeyCode::Left, KeyModifiers::NONE));
        a.on_key(key(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(a.input, "hélo ");
        a.on_key(key(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(a.input, "hél\no ");
        a.on_key(KeyEvent { kind: KeyEventKind::Release, ..key(KeyCode::Char('x'), KeyModifiers::NONE) });
        assert_eq!(a.input, "hél\no ");
        a.on_paste("a\r\nb");
        assert_eq!(a.input, "hél\na\nbo ");
    }

    #[test]
    fn a_resumed_session_shows_its_history() {
        use crimson_api::{Message, Role, ToolCall};
        use crimson_session::Event as E;
        let call = |id: &str, args: &str| Message {
            tool_calls: vec![ToolCall { id: id.into(), name: "run_command".into(), arguments: args.into() }],
            ..Message::new(Role::Assistant, "")
        };
        let m = |message| E::Message { agent: "lead".into(), message, thinking: None };
        let events = vec![
            E::User { agent: "lead".into(), text: "run the tests".into(), time: String::new() },
            m(call("1", r#"{"command":"cargo test"}"#)),
            m(Message::tool_result("1", "exit code 0, 1.0 s")),
            m(Message::new(Role::Assistant, "All pass.")),
            E::User { agent: "lead".into(), text: "again".into(), time: String::new() },
            m(call("2", r#"{"command":"cargo test -q"}"#)),
        ];
        let mut a = app();
        a.history(&events, "lead");
        let tools: Vec<(String, bool)> = a
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Tool(t) => Some((t.summary.clone().unwrap(), t.error)),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            [("$ cargo test".to_string(), false), ("$ cargo test -q (not run: the session ended)".to_string(), true)]
        );
        assert!(matches!(a.entries.last(), Some(Entry::Notice(n)) if n.starts_with("Resumed: 2 earlier requests")));
    }

    #[test]
    fn ctrl_c_clears_then_quits() {
        let mut a = app();
        typed(&mut a, "x");
        assert_eq!(a.on_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::None);
        assert!(a.input.is_empty());
        assert_eq!(a.on_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::Quit);
    }
}

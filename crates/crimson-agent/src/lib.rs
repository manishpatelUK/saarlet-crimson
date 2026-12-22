//! Crimson's agents: the loop that sends a conversation to the model, runs the tools it asks for
//! (with permission), and keeps going until it answers.

pub mod codemaster;
pub mod compact;
pub mod edits;
pub mod prompt;
mod repair;
pub mod resume;
pub mod roles;
pub mod trust;
pub mod web;

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crimson_api::{
    ApiError, ChatEvent, ChatRequest, Client, Message, Piece, Role, ThinkSplitter, ToolCall, ToolSpec, Usage,
};
use crimson_session::{Event, Session};
use crimson_tools::permissions::Decision;
use crimson_tools::{Effect, FileChange, Mode, Permissions, Workspace};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// What an agent tells the interface as it works.
#[derive(Debug)]
pub enum AgentEvent {
    /// The codemaster's advice, shown to the user (the lead gets it too).
    Advice {
        from: String,
        about: &'static str,
        text: String,
    },
    /// Answer text.
    Text {
        agent: String,
        delta: String,
    },
    Thinking {
        agent: String,
        delta: String,
    },
    /// The text shown so far was thinking (a template opened it).
    WasThinking {
        agent: String,
    },
    /// A model reply began (one per round).
    Reply {
        agent: String,
    },
    ToolStart {
        agent: String,
        id: String,
        title: String,
    },
    ToolDone {
        agent: String,
        id: String,
        summary: String,
        error: bool,
        change: Option<FileChange>,
    },
    /// The user must decide; answer through `reply`.
    Approval(ApprovalRequest),
    Notice {
        agent: String,
        text: String,
    },
    Usage {
        agent: String,
        usage: Usage,
    },
    Todo {
        agent: String,
        items: Vec<TodoItem>,
    },
    /// A subagent started on a task.
    AgentStart {
        agent: String,
        role: String,
        task: String,
    },
    /// A subagent finished; `summary` is its answer's first line, or why it stopped.
    AgentDone {
        agent: String,
        summary: String,
        ok: bool,
    },
    /// The edit queue changed.
    Edits {
        open: usize,
    },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TodoItem {
    pub text: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Debug)]
pub struct ApprovalRequest {
    pub agent: String,
    pub title: String,
    pub effect: Effect,
    /// Why it asks beyond the mode (the built-in list), if so.
    pub why: Option<String>,
    pub reply: oneshot::Sender<Approval>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    Once,
    /// For a command: add its prefix to the project's allow list. For an edit: switch to auto-edit.
    Always,
    No(Option<String>),
}

/// What a turn ended with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEnd {
    /// The model answered; its final text.
    Done(String),
    Stopped,
    Failed(String),
    /// Too many rounds of tool calls without an answer.
    RoundLimit,
}

/// What an agent's turn runs with.
#[derive(Clone)]
pub struct Env {
    pub client: Client,
    pub ws: Workspace,
    pub permissions: Arc<Mutex<Permissions>>,
    /// Where "always" adds command prefixes.
    pub permissions_file: Option<trust::PermissionsPaths>,
    pub session: Option<Arc<Mutex<Session>>>,
    pub events: mpsc::UnboundedSender<AgentEvent>,
    /// Ask the user (false: anything that would ask is refused, for non-interactive runs).
    pub interactive: bool,
    /// The roles subagents can take.
    pub roles: Arc<roles::Roles>,
    pub edits: Arc<Mutex<edits::EditQueue>>,
    /// Subagents that may run at once (the node's free capacity).
    pub slots: Arc<tokio::sync::Semaphore>,
    /// Web tools, when configured.
    pub web: Option<web::WebConfig>,
    /// Web hosts the user allowed for this session.
    pub web_hosts: Arc<Mutex<HashSet<String>>>,
    /// Numbers subagents.
    pub counter: Arc<AtomicU32>,
    /// The project's own roles, for `/trust`.
    pub project_roles: Option<roles::ProjectRoles>,
    /// Long-term memory, when enabled.
    pub memory: Option<Arc<tokio::sync::Mutex<crimson_memory::Memory>>>,
    /// The codemaster, when one is configured; it advises only while `codemaster_on`.
    pub codemaster: Option<Arc<codemaster::Codemaster>>,
    pub codemaster_on: Arc<std::sync::atomic::AtomicBool>,
}

impl Env {
    /// An environment with the built-in roles, an empty edit queue, two subagent slots and no web.
    pub fn new(
        client: Client,
        ws: Workspace,
        permissions: Permissions,
        events: mpsc::UnboundedSender<AgentEvent>,
        interactive: bool,
    ) -> Self {
        Env {
            client,
            ws,
            permissions: Arc::new(Mutex::new(permissions)),
            permissions_file: None,
            session: None,
            events,
            interactive,
            roles: Arc::new(roles::Roles::built_in()),
            edits: Default::default(),
            slots: Arc::new(tokio::sync::Semaphore::new(2)),
            web: None,
            web_hosts: Default::default(),
            counter: Default::default(),
            project_roles: None,
            memory: None,
            codemaster: None,
            codemaster_on: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }
}

pub struct Agent {
    pub id: String,
    pub model: String,
    /// `messages[0]` is the system message.
    pub messages: Vec<Message>,
    pub tools: Vec<&'static str>,
    /// The model's context window in tokens.
    pub context_limit: usize,
    /// Rounds of tool calls per turn before giving up.
    pub max_rounds: usize,
    /// The prompt size the node reported last.
    pub last_prompt_tokens: u64,
    pub todo: Vec<TodoItem>,
    /// Files changed in this turn since a command last ran.
    unchecked: bool,
    /// The last command after a change failed.
    check_failed: bool,
    /// This turn: the request, files changed (original and current text), and what the codemaster saw.
    turn_task: String,
    turn_files: std::collections::BTreeMap<String, (Option<String>, Option<String>)>,
    plan_reviewed: bool,
    changes_reviewed: bool,
    /// The last check that failed after a change: the command and what the model got back.
    last_failed_check: Option<String>,
}

pub const TODO: &str = "todo";
pub const SPAWN_AGENT: &str = "spawn_agent";
pub const REQUEST_EDIT: &str = "request_edit";
pub const RESOLVE_EDIT: &str = "resolve_edit";
pub const WEB_SEARCH: &str = "web_search";
pub const WEB_FETCH: &str = "web_fetch";
pub const MEMORY_QUERY: &str = "memory_query";
pub const MEMORY_WRITE: &str = "memory_write";

/// The lead's tools when it can delegate.
pub const LEAD_TOOLS: &[&str] = &[
    crimson_tools::tools::READ_FILE,
    crimson_tools::tools::LIST_FILES,
    crimson_tools::tools::GLOB,
    crimson_tools::tools::GREP,
    crimson_tools::tools::EDIT,
    crimson_tools::tools::WRITE_FILE,
    crimson_tools::tools::RUN_COMMAND,
    TODO,
    SPAWN_AGENT,
    RESOLVE_EDIT,
    MEMORY_QUERY,
    MEMORY_WRITE,
];

/// The lead's tools without subagents (memory on).
pub const SOLO_TOOLS: &[&str] = &[
    crimson_tools::tools::READ_FILE,
    crimson_tools::tools::LIST_FILES,
    crimson_tools::tools::GLOB,
    crimson_tools::tools::GREP,
    crimson_tools::tools::EDIT,
    crimson_tools::tools::WRITE_FILE,
    crimson_tools::tools::RUN_COMMAND,
    TODO,
    MEMORY_QUERY,
    MEMORY_WRITE,
];

/// The longest subagent answer passed back to the agent that asked, in characters.
const SUBAGENT_ANSWER: usize = 6000;

const REPEAT_HINT: &str = "\n\nYou made this exact call before and it failed the same way. Do not repeat it: \
read the file again and copy the text exactly, try a different approach, or ask the user.";

const EDIT_REPEAT_HINT: &str = " If you mean to rewrite most of the file, use write_file with its whole new \
content instead.";

/// Identical failures of one call in a turn after which the turn ends.
const STUCK_AFTER: usize = 4;

const CHECK_NUDGE: &str = "You changed files but ran nothing afterwards to check them. Run the tests, the build \
or the changed script now with run_command and fix what fails; if that is not possible, say why.";

const GARBLED_CALL: &str = "Your last reply contains a tool call that could not be read, so nothing ran. \
The arguments must be valid JSON: inside strings, write a quote as \\\" and a new line as \\n. Make the call \
again (for a long edit, use a shorter old_text that is unique in the file).";

const UNREAD_TEXT_CALL: &str = "\n\n(Your reply also had a tool call written as text that could not be read, \
so that call did not run. The arguments must be valid JSON: inside strings, write a quote as \\\" and a new line \
as \\n. Make it again.)";

/// Whether an answer is really a tool call in text form (the whole of it).
fn looks_like_a_tool_call(answer: &str) -> bool {
    repair::is_text_call(answer)
}

/// After how many changed files in a turn the codemaster reviews the changes.
const CHANGES_REVIEW_FILES: usize = 4;

const FAILED_NUDGE: &str = "Your last command after changing files failed, so the change is not shown to work. \
Fix the cause and run the check again; if it cannot pass here (a tool is missing and cannot be replaced), say \
plainly that the change is untested and why. Do not say it passed.";

/// The tools of the single coding agent of phase 1.
pub const CODING_TOOLS: &[&str] = &[
    crimson_tools::tools::READ_FILE,
    crimson_tools::tools::LIST_FILES,
    crimson_tools::tools::GLOB,
    crimson_tools::tools::GREP,
    crimson_tools::tools::EDIT,
    crimson_tools::tools::WRITE_FILE,
    crimson_tools::tools::RUN_COMMAND,
    TODO,
];

impl Agent {
    pub fn new(id: &str, model: &str, system: String, tools: &[&'static str], context_limit: usize) -> Self {
        Agent {
            id: id.to_string(),
            model: model.to_string(),
            messages: vec![Message::new(Role::System, system)],
            tools: tools.to_vec(),
            context_limit,
            max_rounds: 60,
            last_prompt_tokens: 0,
            todo: Vec::new(),
            unchecked: false,
            check_failed: false,
            turn_task: String::new(),
            turn_files: Default::default(),
            plan_reviewed: false,
            changes_reviewed: false,
            last_failed_check: None,
        }
    }

    /// Continues a logged conversation: the system message stays, the rest comes from the log.
    pub fn restore(&mut self, messages: Vec<Message>) {
        self.messages.truncate(1);
        self.messages.extend(messages);
    }

    fn specs(&self, env: &Env) -> Vec<ToolSpec> {
        let mut out: Vec<ToolSpec> = crimson_tools::specs(&self.tools, &env.ws)
            .into_iter()
            .map(|s| ToolSpec { name: s.name.to_string(), description: s.description, parameters: s.parameters })
            .collect();
        let has = |t: &str| self.tools.contains(&t);
        if has(SPAWN_AGENT) {
            out.push(ToolSpec {
                name: SPAWN_AGENT.into(),
                description: format!(
                    "Give a task to a subagent with its own context, and get its answer. Several spawn_agent \
                     calls in one reply run at the same time. The task must say everything the subagent needs: \
                     it sees nothing of this conversation. The roles:\n{}",
                    env.roles.summary()
                ),
                parameters: json!({"type": "object", "properties": {
                    "role": {"type": "string", "description": "One of the roles above"},
                    "task": {"type": "string", "description": "The whole task: goal, files, what to report"}},
                    "required": ["role", "task"]}),
            });
        }
        if has(REQUEST_EDIT) {
            out.push(ToolSpec {
                name: REQUEST_EDIT.into(),
                description: "Ask for a change to a file that you cannot make yourself; it goes to the edit queue, \
                              where the lead or a coder does it or declines it."
                    .into(),
                parameters: json!({"type": "object", "properties": {
                    "path": {"type": "string"},
                    "what": {"type": "string", "description": "The change, precisely"},
                    "why": {"type": "string"}},
                    "required": ["path", "what", "why"]}),
            });
        }
        if has(RESOLVE_EDIT) {
            out.push(ToolSpec {
                name: RESOLVE_EDIT.into(),
                description: "Mark an edit request from the queue as done or declined.".into(),
                parameters: json!({"type": "object", "properties": {
                    "id": {"type": "integer"},
                    "done": {"type": "boolean", "description": "true: done; false: declined"},
                    "note": {"type": "string", "description": "What was done, or why it was declined"}},
                    "required": ["id", "done", "note"]}),
            });
        }
        if has(WEB_SEARCH) && env.web.as_ref().is_some_and(|w| w.searxng.is_some()) {
            out.push(ToolSpec {
                name: WEB_SEARCH.into(),
                description: "Search the web. Returns titles, addresses and snippets; read pages with web_fetch.".into(),
                parameters: json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}),
            });
        }
        if has(WEB_FETCH) && env.web.is_some() {
            out.push(ToolSpec {
                name: WEB_FETCH.into(),
                description: "Read a web page (http or https) as Markdown, in parts of about 14000 characters.".into(),
                parameters: json!({"type": "object", "properties": {
                    "url": {"type": "string"},
                    "part": {"type": "integer", "description": "Which part of a long page (default 1)"}},
                    "required": ["url"]}),
            });
        }
        if has(MEMORY_QUERY) && env.memory.is_some() {
            out.push(ToolSpec {
                name: MEMORY_QUERY.into(),
                description: "Ask the project's memory: what the code defines and where (functions, types, files, \
                              with one-line summaries and who calls what), and notes kept from earlier sessions. \
                              Cheap: use it before searching many files."
                    .into(),
                parameters: json!({"type": "object", "properties": {
                    "question": {"type": "string"},
                    "budget": {"type": "integer", "description": "Most tokens to return (default 1500)"}},
                    "required": ["question"]}),
            });
        }
        if has(MEMORY_WRITE) && env.memory.is_some() {
            out.push(ToolSpec {
                name: MEMORY_WRITE.into(),
                description: "Keep a note for later sessions: one fact, with why it matters and how to apply it. \
                              kind: user (who the user is, their preferences), feedback (how they want the work \
                              done), project (decisions, constraints), reference (where to find things). A note \
                              with the title of an existing one replaces it."
                    .into(),
                parameters: json!({"type": "object", "properties": {
                    "kind": {"type": "string", "enum": ["user", "feedback", "project", "reference"]},
                    "title": {"type": "string"},
                    "body": {"type": "string"},
                    "about": {"type": "array", "items": {"type": "string"},
                              "description": "Files or symbols it concerns (optional)"}},
                    "required": ["kind", "title", "body"]}),
            });
        }
        if self.tools.contains(&TODO) {
            out.push(ToolSpec {
                name: TODO.into(),
                description: "Write or update your plan for a task of several steps, shown to the user. Send the whole list each time.".into(),
                parameters: json!({"type": "object", "properties": {"items": {"type": "array", "items": {
                    "type": "object", "properties": {"text": {"type": "string"}, "done": {"type": "boolean"}}, "required": ["text"]}}},
                    "required": ["items"]}),
            });
        }
        out
    }

    fn log(&self, env: &Env, ev: Event) {
        if let Some(s) = &env.session {
            let _ = s.lock().unwrap().append(&ev);
        }
    }

    fn emit(&self, env: &Env, ev: AgentEvent) {
        let _ = env.events.send(ev);
    }

    fn notice(&self, env: &Env, text: impl Into<String>) {
        self.emit(env, AgentEvent::Notice { agent: self.id.clone(), text: text.into() });
    }

    /// One user request: runs rounds of model replies and tool calls until the model answers.
    pub async fn turn(&mut self, user: &str, env: &Env, cancel: &CancellationToken) -> TurnEnd {
        let note = if self.tools.contains(&RESOLVE_EDIT) && self.tools.contains(&SPAWN_AGENT) {
            env.edits.lock().unwrap().note()
        } else {
            None
        };
        let mut user = match note {
            Some(n) => format!("{user}\n\n({n})"),
            None => user.to_string(),
        };
        if self.id == "lead"
            && let Some(mem) = &env.memory
        {
            let recalled = mem.lock().await.recall(&user, 300).await;
            if !recalled.is_empty() {
                user.push_str(&format!("\n\n(From memory, notes that may apply:\n{recalled})"));
            }
        }
        let user = user.as_str();
        self.turn_task = user.to_string();
        self.turn_files.clear();
        self.plan_reviewed = false;
        self.changes_reviewed = false;
        self.last_failed_check = None;
        self.messages.push(Message::new(Role::User, user));
        self.log(
            env,
            Event::User { agent: self.id.clone(), text: user.to_string(), time: crimson_session::time::now() },
        );
        self.run(env, cancel).await
    }

    /// Runs rounds on the conversation as it stands (after [`Agent::turn`] added the prompt, or after
    /// a resume).
    pub async fn run(&mut self, env: &Env, cancel: &CancellationToken) -> TurnEnd {
        self.unchecked = false;
        self.check_failed = false;
        // Whether the lead was sent back for not checking its changes, and for a failing check: once each.
        let mut nudged = false;
        let mut failed_nudged = false;
        // Whether the lead was already sent back about open edit requests.
        let mut queue_nudged = false;
        // Tool calls written as text (the node could not read them as calls) sent back, this turn.
        let mut garbled = 0;
        // Calls that failed in this turn, by name and arguments, and how often.
        let mut failed: std::collections::HashMap<(String, String), usize> = Default::default();
        for _ in 0..self.max_rounds {
            if cancel.is_cancelled() {
                return TurnEnd::Stopped;
            }
            if compact::needed(self) {
                self.notice(env, "The conversation is near the model's context limit: summarising its earlier part.");
                if let Err(e) = compact::compact(self, env, cancel).await {
                    self.notice(env, format!("Summarising failed ({e}); continuing with the full conversation."));
                }
            }
            let mut reply = match self.reply(env, cancel).await {
                Ok(r) => r,
                Err(end) => return end,
            };
            // A tool call written as text with broken JSON (often unescaped quotes) at the end of the
            // reply: repaired when the repair reads as a call to one of the agent's tools, and run
            // first (it came before any call the node could read).
            let mut unread_call = false;
            if let Some((at, _)) = repair::trailing_call(&reply.message.content) {
                match repair::salvage(&reply.message.content, &self.specs(env)) {
                    Some(call) => {
                        self.notice(env, "Read a tool call the model wrote as text.");
                        reply.message.content.truncate(at);
                        reply.message.content = reply.message.content.trim_end().to_string();
                        reply.message.tool_calls.insert(0, call);
                    }
                    None => unread_call = !reply.message.tool_calls.is_empty(),
                }
            }
            let calls = reply.message.tool_calls.clone();
            let answer = reply.message.content.clone();
            self.messages.push(reply.message.clone());
            self.log(env, Event::Message { agent: self.id.clone(), message: reply.message, thinking: reply.thinking });
            if calls.is_empty() {
                if reply.finish.as_deref() == Some("length") {
                    self.notice(env, "The reply was cut off at the length limit.");
                }
                // A tool call the model wrote with broken JSON reaches us as text: send it back.
                if garbled < 2 && looks_like_a_tool_call(&answer) && !cancel.is_cancelled() {
                    garbled += 1;
                    let m = Message::new(Role::User, GARBLED_CALL);
                    self.messages.push(m.clone());
                    self.log(env, Event::Message { agent: self.id.clone(), message: m, thinking: None });
                    self.notice(env, "The model wrote a tool call that could not be read: asking it to try again.");
                    continue;
                }
                // A lead that answers with edit requests still open is sent back once to resolve them.
                if !queue_nudged && self.id == "lead" && self.tools.contains(&RESOLVE_EDIT) && !cancel.is_cancelled() {
                    let open: Vec<String> =
                        env.edits.lock().unwrap().open().iter().map(|r| format!("#{}", r.id)).collect();
                    if !open.is_empty() {
                        queue_nudged = true;
                        let m = Message::new(
                            Role::User,
                            format!(
                                "Edit requests {} are still open. For each: if it is done, mark it with resolve_edit \
                                 (done: true); else do it or give it to a coder, or decline it with resolve_edit \
                                 (done: false) and the reason. Then answer.",
                                open.join(", ")
                            ),
                        );
                        self.messages.push(m.clone());
                        self.log(env, Event::Message { agent: self.id.clone(), message: m, thinking: None });
                        self.notice(env, "Edit requests are still open: asking the model to resolve them.");
                        continue;
                    }
                }
                // Small models often say they tested a change they never ran. Send them back once.
                let send_back = (self.unchecked && !nudged) || (!self.unchecked && self.check_failed && !failed_nudged);
                if send_back && self.can_run_commands(env) {
                    let (text, why) = if self.unchecked {
                        nudged = true;
                        (
                            CHECK_NUDGE.to_string(),
                            "Files changed but nothing ran to check them: asking the model to check.",
                        )
                    } else {
                        failed_nudged = true;
                        // A stronger model's view of why the check fails, if a codemaster is on.
                        let text = match self.review_failure(env, cancel).await {
                            Some(advice) => format!(
                                "{FAILED_NUDGE}\n\nThe codemaster (a stronger model) looked at the failure:\n{advice}\n\n\
                                 Weigh its advice and fix the cause, then run the check again."
                            ),
                            None => FAILED_NUDGE.to_string(),
                        };
                        (text, "The last check failed: asking the model to fix it or say so.")
                    };
                    let m = Message::new(Role::User, text);
                    self.messages.push(m.clone());
                    self.log(env, Event::Message { agent: self.id.clone(), message: m, thinking: None });
                    self.notice(env, why);
                    continue;
                }
                return TurnEnd::Done(answer);
            }
            // Subagents asked for in this reply run at the same time (up to the free slots).
            let mut spawned: std::collections::HashMap<String, String> = Default::default();
            if self.tools.contains(&SPAWN_AGENT) && !cancel.is_cancelled() {
                let this = &*self;
                let jobs = calls
                    .iter()
                    .filter(|c| c.name == SPAWN_AGENT)
                    .map(|c| async move { (c.id.clone(), this.spawn(c, env, cancel).await) });
                spawned = futures_util::future::join_all(jobs).await.into_iter().collect();
            }
            let mut stopped = false;
            // A call that failed the same way this often ends the turn: the model is stuck.
            let mut stuck: Option<String> = None;
            for call in calls {
                let content = if stopped || cancel.is_cancelled() {
                    stopped = true;
                    "Not run: the user stopped the turn.".to_string()
                } else if let Some(answer) = spawned.remove(&call.id) {
                    answer
                } else {
                    let mut content = self.call(&call, env, cancel).await;
                    if content.starts_with("Error:") || content.starts_with("Not done:") {
                        let n = failed.entry((call.name.clone(), call.arguments.clone())).or_default();
                        *n += 1;
                        if *n >= 2 {
                            content.push_str(REPEAT_HINT);
                            if call.name == crimson_tools::tools::EDIT {
                                content.push_str(EDIT_REPEAT_HINT);
                            }
                        }
                        if *n >= STUCK_AFTER {
                            stuck = Some(crimson_tools::tools::title_of(&call.name, &call.arguments));
                        }
                    }
                    content
                };
                let mut content = content;
                if unread_call {
                    // Said once, with the first result: the text call did not run.
                    unread_call = false;
                    content.push_str(UNREAD_TEXT_CALL);
                }
                let m = Message::tool_result(&call.id, content);
                self.messages.push(m.clone());
                self.log(env, Event::Message { agent: self.id.clone(), message: m, thinking: None });
            }
            if stopped || cancel.is_cancelled() {
                return TurnEnd::Stopped;
            }
            if let Some(title) = stuck {
                let msg = format!(
                    "the model made the same failing call {STUCK_AFTER} times ({title}) and was stopped; \
                     say how to proceed, or try another model"
                );
                return TurnEnd::Failed(msg);
            }
        }
        self.notice(env, format!("Stopped after {} rounds of tool calls without an answer.", self.max_rounds));
        TurnEnd::RoundLimit
    }

    /// One model reply, streamed to the interface. Retries while the node is busy.
    async fn reply(&mut self, env: &Env, cancel: &CancellationToken) -> Result<Reply, TurnEnd> {
        let req = ChatRequest {
            model: self.model.clone(),
            messages: self.messages.clone(),
            tools: self.specs(env),
            tool_choice: None,
            ..Default::default()
        };
        let mut attempt = 0;
        let mut stream = loop {
            let r = tokio::select! {
                r = env.client.chat(&req) => r,
                _ = cancel.cancelled() => return Err(TurnEnd::Stopped),
            };
            match r {
                Ok(s) => break s,
                Err(ApiError::Busy { retry_after, .. }) if attempt < 30 => {
                    attempt += 1;
                    let wait = retry_after.unwrap_or(Duration::from_secs(2)).min(Duration::from_secs(30));
                    if attempt == 1 {
                        self.notice(env, "The node is busy; waiting for a free slot.");
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = cancel.cancelled() => return Err(TurnEnd::Stopped),
                    }
                }
                Err(e) => return Err(TurnEnd::Failed(e.to_string())),
            }
        };
        self.emit(env, AgentEvent::Reply { agent: self.id.clone() });
        let mut split = ThinkSplitter::new();
        let (mut text, mut thinking) = (String::new(), String::new());
        let mut calls = Vec::new();
        let mut finish = None;
        loop {
            let ev = tokio::select! {
                ev = stream.next() => ev,
                _ = cancel.cancelled() => {
                    drop(stream); // closes the connection: the node stops generating
                    self.pieces(env, split.finish(), &mut text, &mut thinking);
                    if !text.trim().is_empty() {
                        let m = Message::new(Role::Assistant, text.trim().to_string());
                        self.messages.push(m.clone());
                        self.log(env, Event::Message { agent: self.id.clone(), message: m, thinking: none_if_empty(thinking) });
                    }
                    return Err(TurnEnd::Stopped);
                }
            };
            match ev {
                None => break,
                Some(Err(e)) => return Err(TurnEnd::Failed(e.to_string())),
                Some(Ok(ChatEvent::Delta(d))) => {
                    let p = split.push(&d);
                    self.pieces(env, p, &mut text, &mut thinking);
                }
                Some(Ok(ChatEvent::ToolCall(c))) => calls.push(c),
                Some(Ok(ChatEvent::Finish(f))) => finish = Some(f),
                Some(Ok(ChatEvent::Usage(u))) => {
                    self.last_prompt_tokens = u.prompt_tokens + u.completion_tokens;
                    self.emit(env, AgentEvent::Usage { agent: self.id.clone(), usage: u });
                }
            }
        }
        self.pieces(env, split.finish(), &mut text, &mut thinking);
        let message = Message { tool_calls: calls, ..Message::new(Role::Assistant, text.trim().to_string()) };
        Ok(Reply { message, thinking: none_if_empty(thinking), finish })
    }

    fn pieces(&self, env: &Env, pieces: Vec<Piece>, text: &mut String, thinking: &mut String) {
        for p in pieces {
            match p {
                Piece::Text(t) => {
                    text.push_str(&t);
                    self.emit(env, AgentEvent::Text { agent: self.id.clone(), delta: t });
                }
                Piece::Thinking(t) => {
                    thinking.push_str(&t);
                    self.emit(env, AgentEvent::Thinking { agent: self.id.clone(), delta: t });
                }
                Piece::WasThinking => {
                    *thinking = std::mem::take(text) + thinking;
                    self.emit(env, AgentEvent::WasThinking { agent: self.id.clone() });
                }
            }
        }
    }

    /// Runs one tool call; returns what the model gets.
    async fn call(&mut self, call: &ToolCall, env: &Env, cancel: &CancellationToken) -> String {
        let agent = self.id.clone();
        if call.name == TODO {
            let saved = self.todo_call(call, env);
            return match self.review_plan(env, cancel).await {
                Some(advice) => format!(
                    "{saved}\n\nThe codemaster (a stronger model) reviewed this plan:\n{advice}\n\nWeigh its advice: \
                     follow what is right and update the plan with todo if needed, then carry on with the task now. \
                     In your final answer, say which points you did not take and why."
                ),
                None => saved,
            };
        }
        if [REQUEST_EDIT, RESOLVE_EDIT, WEB_SEARCH, WEB_FETCH, MEMORY_QUERY, MEMORY_WRITE].contains(&call.name.as_str())
            && self.tools.contains(&call.name.as_str())
        {
            return self.own_tool(call, env, cancel).await;
        }
        if !self.tools.contains(&call.name.as_str()) {
            let msg = format!("there is no tool named `{}`; the tools are: {}", call.name, self.tools.join(", "));
            self.emit(
                env,
                AgentEvent::ToolStart { agent: agent.clone(), id: call.id.clone(), title: call.name.clone() },
            );
            self.emit(
                env,
                AgentEvent::ToolDone { agent, id: call.id.clone(), summary: shorten(&msg), error: true, change: None },
            );
            return format!("Error: {msg}");
        }
        let prepared = match crimson_tools::prepare(&call.name, &call.arguments, &env.ws) {
            Ok(p) => p,
            Err(e) => {
                self.emit(
                    env,
                    AgentEvent::ToolStart { agent: agent.clone(), id: call.id.clone(), title: call.name.clone() },
                );
                self.emit(
                    env,
                    AgentEvent::ToolDone {
                        agent,
                        id: call.id.clone(),
                        summary: shorten(&e),
                        error: true,
                        change: None,
                    },
                );
                return format!("Error: {e}");
            }
        };
        self.emit(
            env,
            AgentEvent::ToolStart { agent: agent.clone(), id: call.id.clone(), title: prepared.title.clone() },
        );
        if let Err(content) = self.permit(&prepared.effect, &prepared.title, &call.id, env, cancel).await {
            return content;
        }
        let refused = |why: String| {
            self.emit(
                env,
                AgentEvent::ToolDone {
                    agent: agent.clone(),
                    id: call.id.clone(),
                    summary: shorten(&why),
                    error: true,
                    change: None,
                },
            );
            format!("Not done: {why}")
        };
        if let (Effect::Change(c), Some(s)) = (&prepared.effect, &env.session) {
            let r = s.lock().unwrap().snapshot(&c.rel, &c.path, c.before.as_deref());
            if let Err(e) = r {
                return refused(format!("could not keep a copy of {} for undo ({e}), so it was not changed", c.rel));
            }
        }
        let out = prepared.execute(&env.ws, cancel).await;
        match &prepared.effect {
            Effect::Change(_) if out.change.is_some() => {
                self.unchecked = true;
                self.check_failed = false;
            }
            Effect::Command { command, .. } => {
                // A failing command after a change counts as a failed check, until one succeeds.
                if self.unchecked || self.check_failed {
                    self.check_failed = out.error;
                    if out.error {
                        self.last_failed_check = Some(format!("$ {command}\n{}", out.content));
                    }
                }
                self.unchecked = false;
            }
            _ => {}
        }
        if let Some(c) = &out.change {
            let e = self.turn_files.entry(c.rel.clone()).or_insert_with(|| (c.before.clone(), None));
            e.1 = Some(c.after.clone());
        }
        if let (Some(c), Some(s)) = (&out.change, &env.session) {
            let (added, removed) = c.counts();
            let mut s = s.lock().unwrap();
            let turn = s.turn();
            let _ = s.append(&Event::Change { agent: agent.clone(), turn, path: c.rel.clone(), added, removed });
        }
        self.emit(
            env,
            AgentEvent::ToolDone {
                agent,
                id: call.id.clone(),
                summary: out.summary.clone(),
                error: out.error,
                change: out.change.clone(),
            },
        );
        // A change across many files: the codemaster looks at the work so far, once a turn.
        if out.change.is_some()
            && self.turn_files.len() >= CHANGES_REVIEW_FILES
            && let Some(advice) = self.review_changes(env, cancel).await
        {
            return format!(
                "{}\n\nThe codemaster (a stronger model) reviewed your changes so far:\n{advice}\n\nWeigh its \
                 advice and carry on: fix what is right as part of the task. In your final answer, say which points \
                 you did not take and why.",
                out.content
            );
        }
        out.content
    }

    fn codemaster<'a>(&self, env: &'a Env) -> Option<&'a Arc<codemaster::Codemaster>> {
        let on = env.codemaster_on.load(std::sync::atomic::Ordering::Relaxed);
        env.codemaster.as_ref().filter(|_| on && self.id == "lead")
    }

    async fn ask_codemaster(
        &self,
        env: &Env,
        kind: codemaster::Review,
        material: String,
        cancel: &CancellationToken,
    ) -> Option<String> {
        let cm = self.codemaster(env)?.clone();
        let about = match kind {
            codemaster::Review::Plan => "the plan",
            codemaster::Review::Changes => "the changes",
            codemaster::Review::Failure => "the failing check",
        };
        let id = format!("codemaster-{}", env.counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        self.emit(
            env,
            AgentEvent::ToolStart {
                agent: self.id.clone(),
                id: id.clone(),
                title: format!("{} reviews {about}", cm.label()),
            },
        );
        let r = cm.advise(kind, &material, cancel).await;
        let (summary, error) = match &r {
            Ok(a) => (format!("{} reviewed {about} ({} lines)", cm.label(), a.lines().count()), false),
            Err(e) => (format!("{}: {e}", cm.label()), true),
        };
        self.emit(env, AgentEvent::ToolDone { agent: self.id.clone(), id, summary, error, change: None });
        let advice = r.ok()?;
        self.log(
            env,
            Event::Message {
                agent: "codemaster".into(),
                message: Message::new(Role::Assistant, format!("[review of {about}]\n{advice}")),
                thinking: None,
            },
        );
        self.emit(env, AgentEvent::Advice { from: cm.name.clone(), about, text: advice.clone() });
        Some(advice)
    }

    /// The codemaster's review of the lead's first plan in a turn (a plan of several steps).
    async fn review_plan(&mut self, env: &Env, cancel: &CancellationToken) -> Option<String> {
        if self.plan_reviewed || self.todo.len() < 3 || self.codemaster(env).is_none() {
            return None;
        }
        self.plan_reviewed = true;
        let plan: Vec<String> =
            self.todo.iter().map(|t| format!("- [{}] {}", if t.done { "x" } else { " " }, t.text)).collect();
        let material = format!(
            "The task:\n{}\n\nThe plan:\n{}\n\n{}\n\nWhat the assistant has looked at so far:\n{}",
            self.turn_task,
            plan.join("\n"),
            crimson_tools::platform::project_facts(env.ws.root()),
            self.looked_at()
        );
        self.ask_codemaster(env, codemaster::Review::Plan, material, cancel).await
    }

    /// The codemaster's review of this turn's changes so far (once a turn).
    async fn review_changes(&mut self, env: &Env, cancel: &CancellationToken) -> Option<String> {
        if self.changes_reviewed || self.codemaster(env).is_none() {
            return None;
        }
        self.changes_reviewed = true;
        let material = format!("The task:\n{}\n\nThe changes so far:\n{}", self.turn_task, self.turn_diff());
        self.ask_codemaster(env, codemaster::Review::Changes, material, cancel).await
    }

    /// The codemaster's view of a check that still fails after the lead's changes (once a turn, when the
    /// lead tries to finish with it failing).
    async fn review_failure(&mut self, env: &Env, cancel: &CancellationToken) -> Option<String> {
        let failed = self.last_failed_check.clone()?;
        self.codemaster(env)?;
        let material = format!(
            "The task:\n{}\n\n{}\n\nThe changes so far:\n{}\n\nThe check that fails:\n{failed}",
            self.turn_task,
            crimson_tools::platform::project_facts(env.ws.root()),
            self.turn_diff()
        );
        self.ask_codemaster(env, codemaster::Review::Failure, material, cancel).await
    }

    /// This turn's changes as a diff.
    pub fn turn_diff(&self) -> String {
        self.turn_files
            .iter()
            .map(|(rel, (before, after))| match after {
                Some(a) => crimson_tools::diff::unified(rel, before.as_deref(), a),
                None => format!("--- a/{rel}\n+++ /dev/null\n(deleted)\n"),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The files read and searches made in this turn, as call titles.
    fn looked_at(&self) -> String {
        let start =
            self.messages.iter().rposition(|m| m.role == Role::User && m.content == self.turn_task).unwrap_or(0);
        let titles: Vec<String> = self.messages[start..]
            .iter()
            .flat_map(|m| m.tool_calls.iter())
            .filter(|c| c.name != TODO)
            .map(|c| format!("- {}", crimson_tools::tools::title_of(&c.name, &c.arguments)))
            .collect();
        if titles.is_empty() { "(nothing yet)".into() } else { titles.join("\n") }
    }

    /// Checks permission for an effect, asking the user if needed. `Err` holds what the model gets
    /// (the refusal is already shown).
    async fn permit(
        &self,
        effect: &Effect,
        title: &str,
        call_id: &str,
        env: &Env,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let decision = {
            let p = env.permissions.lock().unwrap();
            match effect {
                Effect::Read => Decision::Allow,
                Effect::Change(_) => p.edit(),
                Effect::Command { command, .. } => p.command(command),
                Effect::Web { host, .. } => {
                    if p.mode == Mode::Auto || env.web_hosts.lock().unwrap().contains(host) {
                        Decision::Allow
                    } else {
                        Decision::Ask { why: None }
                    }
                }
            }
        };
        let refused = |why: String| {
            self.emit(
                env,
                AgentEvent::ToolDone {
                    agent: self.id.clone(),
                    id: call_id.to_string(),
                    summary: shorten(&why),
                    error: true,
                    change: None,
                },
            );
            format!("Not done: {why}")
        };
        match decision {
            Decision::Allow => Ok(()),
            Decision::Deny(why) => Err(refused(why)),
            Decision::Ask { why } => {
                if !env.interactive {
                    let mode = env.permissions.lock().unwrap().mode;
                    return Err(refused(format!(
                        "this needs the user's approval, and Crimson is running without a terminal in {} mode{}",
                        mode.label(),
                        why.map(|w| format!(" ({w})")).unwrap_or_default()
                    )));
                }
                let (tx, rx) = oneshot::channel();
                self.emit(
                    env,
                    AgentEvent::Approval(ApprovalRequest {
                        agent: self.id.clone(),
                        title: title.to_string(),
                        effect: effect.clone(),
                        why,
                        reply: tx,
                    }),
                );
                let answer = tokio::select! {
                    a = rx => a.unwrap_or(Approval::No(None)),
                    _ = cancel.cancelled() => return Err("Not run: the user stopped the turn.".into()),
                };
                match answer {
                    Approval::Once => Ok(()),
                    Approval::Always => {
                        self.always(effect, env);
                        Ok(())
                    }
                    Approval::No(reason) => Err(refused(match reason {
                        Some(r) if !r.trim().is_empty() => format!("the user declined, saying: {}", r.trim()),
                        _ => "the user declined; ask them what to do instead, or try another way".into(),
                    })),
                }
            }
        }
    }

    /// The tools Crimson runs itself: the edit queue and the web.
    async fn own_tool(&self, call: &ToolCall, env: &Env, cancel: &CancellationToken) -> String {
        let agent = self.id.clone();
        let args: serde_json::Value = serde_json::from_str(&call.arguments).unwrap_or_default();
        let s = |k: &str| args.get(k).and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
        let start = |title: String| {
            self.emit(env, AgentEvent::ToolStart { agent: agent.clone(), id: call.id.clone(), title });
        };
        let done = |summary: String, error: bool| {
            self.emit(
                env,
                AgentEvent::ToolDone { agent: agent.clone(), id: call.id.clone(), summary, error, change: None },
            );
        };
        let fail = |title: String, e: String| {
            start(title);
            done(shorten(&e), true);
            format!("Error: {e}")
        };
        let log = |ev: Event| {
            env.edits.lock().unwrap().apply(&ev);
            if let Some(s) = &env.session {
                let _ = s.lock().unwrap().append(&ev);
            }
            let open = env.edits.lock().unwrap().open().len();
            self.emit(env, AgentEvent::Edits { open });
        };
        match call.name.as_str() {
            REQUEST_EDIT => {
                let (path, what, why) = (s("path"), s("what"), s("why"));
                if path.is_empty() || what.is_empty() {
                    return fail("request an edit".into(), "path and what are required".into());
                }
                if let Err(e) = env.ws.fence.resolve(&path) {
                    return fail(format!("request an edit to {path}"), e);
                }
                // The same request twice (small models repeat themselves): one entry.
                let same = env
                    .edits
                    .lock()
                    .unwrap()
                    .open()
                    .iter()
                    .find(|r| r.path == path && r.what.trim().eq_ignore_ascii_case(what.trim()))
                    .map(|r| r.id);
                if let Some(id) = same {
                    return format!("This is already on the queue as edit request #{id}.");
                }
                let id = env.edits.lock().unwrap().next_id();
                start(format!("request edit #{id}: {path}"));
                log(Event::EditRequested { id, by: agent.clone(), path: path.clone(), what, why });
                done(format!("asked for an edit to {path} (#{id})"), false);
                format!("Edit request #{id} is on the queue; the lead will do it, give it to a coder, or decline it.")
            }
            RESOLVE_EDIT => {
                let id = args.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let done_it = args.get("done").and_then(|v| v.as_bool()).unwrap_or(true);
                let note = s("note");
                let open = env.edits.lock().unwrap().open().iter().any(|r| r.id == id);
                if !open {
                    let open_ids: Vec<String> =
                        env.edits.lock().unwrap().open().iter().map(|r| format!("#{}", r.id)).collect();
                    return fail(
                        format!("resolve edit #{id}"),
                        format!(
                            "there is no open edit request #{id}; the open ones are: {}",
                            if open_ids.is_empty() { "none".into() } else { open_ids.join(", ") }
                        ),
                    );
                }
                let word = if done_it { "done" } else { "declined" };
                start(format!("edit #{id} {word}"));
                log(Event::EditResolved { id, by: agent.clone(), done: done_it, note });
                done(format!("edit request #{id} {word}"), false);
                format!("Edit request #{id} is marked {word}.")
            }
            WEB_SEARCH | WEB_FETCH => {
                let Some(cfg) = env.web.clone() else {
                    return fail(
                        call.name.clone(),
                        "web tools are not configured ([web] in ~/.crimson/config.toml)".into(),
                    );
                };
                let (host, title, what) = if call.name == WEB_SEARCH {
                    let q = s("query");
                    if q.is_empty() {
                        return fail("search the web".into(), "query is required".into());
                    }
                    let host = cfg.searxng.as_deref().and_then(|u| web::host_of(u).ok()).unwrap_or_default();
                    (host, format!("search the web: {q}"), format!("Search the web for: {q}"))
                } else {
                    let url = s("url");
                    match web::host_of(&url) {
                        Ok(h) => {
                            (h, format!("fetch {}", crimson_tools::shorten::line(&url, 100)), format!("Fetch {url}"))
                        }
                        Err(e) => return fail(format!("fetch {url}"), e),
                    }
                };
                start(title.clone());
                if let Err(content) = self.permit(&Effect::Web { host, what }, &title, &call.id, env, cancel).await {
                    return content;
                }
                let (query, url) = (s("query"), s("url"));
                let r = if call.name == WEB_SEARCH {
                    tokio::select! {
                        r = web::search(&query, &cfg, 8) => r,
                        _ = cancel.cancelled() => Err("stopped by the user".into()),
                    }
                } else {
                    let part = args.get("part").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                    tokio::select! {
                        r = web::fetch(&url, &cfg) => r.map(|p| web::fetch_result(&p, part)),
                        _ = cancel.cancelled() => Err("stopped by the user".into()),
                    }
                };
                match r {
                    Ok(text) => {
                        done(format!("{title} ({} characters)", text.chars().count()), false);
                        text
                    }
                    Err(e) => {
                        done(shorten(&e), true);
                        format!("Error: {e}")
                    }
                }
            }
            MEMORY_QUERY | MEMORY_WRITE => {
                let Some(mem) = env.memory.clone() else {
                    return fail(call.name.clone(), "memory is off ([memory] enabled = false)".into());
                };
                if call.name == MEMORY_QUERY {
                    let q = s("question");
                    if q.is_empty() {
                        return fail("ask memory".into(), "question is required".into());
                    }
                    let budget = args.get("budget").and_then(|v| v.as_u64()).unwrap_or(1500).clamp(100, 6000) as usize;
                    start(format!("ask memory: {}", crimson_tools::shorten::line(&q, 80)));
                    let answer = mem.lock().await.query(&q, budget).await;
                    done(format!("ask memory ({} lines)", answer.lines().count()), false);
                    answer
                } else {
                    let (kind, title, body) = (s("kind"), s("title"), s("body"));
                    let about: Vec<String> = args
                        .get("about")
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    start(format!("remember: {title}"));
                    match mem.lock().await.write_note(&kind, &title, &body, &about).await {
                        Ok(r) => {
                            done(format!("remembered: {title}"), false);
                            r
                        }
                        Err(e) => {
                            done(shorten(&e), true);
                            format!("Error: {e}")
                        }
                    }
                }
            }
            other => fail(other.to_string(), format!("there is no tool named `{other}`")),
        }
    }

    /// Runs a subagent on a task (`spawn_agent`); returns its answer for the agent that asked.
    fn spawn<'a>(
        &'a self,
        call: &'a ToolCall,
        env: &'a Env,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = String> + Send + 'a>> {
        Box::pin(async move {
            let args: serde_json::Value = serde_json::from_str(&call.arguments).unwrap_or_default();
            let role_name = args.get("role").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let task = args.get("task").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let fail = |e: String| {
                self.emit(
                    env,
                    AgentEvent::ToolStart {
                        agent: self.id.clone(),
                        id: call.id.clone(),
                        title: format!("spawn {role_name}"),
                    },
                );
                self.emit(
                    env,
                    AgentEvent::ToolDone {
                        agent: self.id.clone(),
                        id: call.id.clone(),
                        summary: shorten(&e),
                        error: true,
                        change: None,
                    },
                );
                format!("Error: {e}")
            };
            let Some(role) = env.roles.get(&role_name).cloned() else {
                let names: Vec<&str> = env.roles.roles.iter().map(|r| r.name.as_str()).collect();
                return fail(format!("there is no role `{role_name}`; the roles are: {}", names.join(", ")));
            };
            if task.is_empty() {
                return fail("task is required: say everything the subagent needs".into());
            }
            let n = env.counter.fetch_add(1, Ordering::Relaxed) + 1;
            let id = format!("{}-{n}", role.name);
            self.emit(
                env,
                AgentEvent::ToolStart {
                    agent: self.id.clone(),
                    id: call.id.clone(),
                    title: format!("{id}: {}", crimson_tools::shorten::line(task.lines().next().unwrap_or(""), 90)),
                },
            );
            // Wait for a free slot on the node.
            let _permit = tokio::select! {
                p = env.slots.acquire() => p.ok(),
                _ = cancel.cancelled() => return "Not run: the user stopped the turn.".into(),
            };
            self.emit(env, AgentEvent::AgentStart { agent: id.clone(), role: role.name.clone(), task: task.clone() });
            let system = prompt::subagent(&role, &env.ws.platform, env.ws.root());
            let model = role.model.clone().unwrap_or_else(|| self.model.clone());
            let mut sub = Agent::new(&id, &model, system, &role.tools, self.context_limit);
            sub.max_rounds = 40;
            let before = env.edits.lock().unwrap().next_id();
            let end = sub.turn(&task, env, cancel).await;
            let asked: Vec<String> =
                env.edits.lock().unwrap().items.iter().filter(|r| r.id >= before).map(|r| r.line()).collect();
            let (text, ok) = match end {
                TurnEnd::Done(a) => (a, true),
                TurnEnd::Stopped => ("(stopped by the user before it answered)".into(), false),
                TurnEnd::Failed(e) => (format!("(it failed: {e})"), false),
                TurnEnd::RoundLimit => ("(it made too many tool calls without answering)".into(), false),
            };
            let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
            self.emit(env, AgentEvent::AgentDone { agent: id.clone(), summary: shorten(&first), ok });
            self.emit(
                env,
                AgentEvent::ToolDone {
                    agent: self.id.clone(),
                    id: call.id.clone(),
                    summary: format!("{id}: {}", shorten(&first)),
                    error: !ok,
                    change: None,
                },
            );
            let mut out = format!("{id} ({}) answered:\n", role.name);
            out.push_str(&crimson_tools::shorten::head_tail(&text, 200, 40, SUBAGENT_ANSWER).0);
            if !asked.is_empty() {
                out.push_str(&format!("\n\nIt asked for these edits (now on the queue):\n{}", asked.join("\n")));
            }
            out
        })
    }

    /// Whether a command could run now (allowed, or the user can be asked).
    fn can_run_commands(&self, env: &Env) -> bool {
        self.tools.contains(&crimson_tools::tools::RUN_COMMAND)
            && (env.interactive || env.permissions.lock().unwrap().mode == Mode::Auto)
    }

    fn always(&self, effect: &Effect, env: &Env) {
        match effect {
            Effect::Command { command, .. } => {
                let prefix = Permissions::suggest_prefix(command);
                if prefix.is_empty() {
                    return;
                }
                env.permissions.lock().unwrap().commands.allow.push(prefix.clone());
                match env.permissions_file.as_ref().map(|p| p.allow(&prefix)) {
                    Some(Err(e)) => self.notice(
                        env,
                        format!("`{prefix}` commands run without asking for now; saving that failed: {e}"),
                    ),
                    Some(Ok(())) => self.notice(
                        env,
                        format!(
                            "`{prefix}` commands now run without asking in this project (.crimson/permissions.toml)."
                        ),
                    ),
                    None => self.notice(env, format!("`{prefix}` commands now run without asking in this session.")),
                }
            }
            Effect::Change(_) => {
                env.permissions.lock().unwrap().mode = Mode::AutoEdit;
                self.notice(env, "Edits now apply without asking (auto-edit mode; Shift+Tab changes it).");
            }
            Effect::Web { host, .. } => {
                env.web_hosts.lock().unwrap().insert(host.clone());
                self.notice(env, format!("{host} is allowed for this session."));
            }
            Effect::Read => {}
        }
    }

    fn todo_call(&mut self, call: &ToolCall, env: &Env) -> String {
        #[derive(serde::Deserialize)]
        struct Args {
            items: Vec<TodoItem>,
        }
        match serde_json::from_str::<Args>(&call.arguments) {
            Ok(a) => {
                self.todo = a.items;
                self.emit(env, AgentEvent::Todo { agent: self.id.clone(), items: self.todo.clone() });
                let done = self.todo.iter().filter(|t| t.done).count();
                format!("Plan saved ({done} of {} done).", self.todo.len())
            }
            Err(e) => format!("Error: the arguments must be {{\"items\": [{{\"text\": …, \"done\": …}}]}} ({e})"),
        }
    }
}

/// Asks the codemaster to review the session's changes (`/review`); `diff` is the session's diff.
/// Returns the advice to give the lead, or why there is none.
pub async fn review_session(env: &Env, task: &str, diff: &str, cancel: &CancellationToken) -> Result<String, String> {
    let cm = env.codemaster.clone().ok_or("no codemaster is configured (see providers.toml)")?;
    if !env.codemaster_on.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("the codemaster is off for this project: /codemaster on".into());
    }
    let material = format!("What the user asked in this session:\n{task}\n\nThe session's changes:\n{diff}");
    let advice = cm.advise(codemaster::Review::Changes, &material, cancel).await?;
    let _ = env.events.send(AgentEvent::Advice { from: cm.name.clone(), about: "the changes", text: advice.clone() });
    Ok(advice)
}

/// What the user typed in a user message: without what Crimson adds to it (recalled notes, the
/// edit-queue note, a compaction summary), and nothing for messages Crimson wrote itself (nudges,
/// a garbled-call notice, the codemaster's review).
fn users_words(content: &str) -> Option<String> {
    let mut c = content;
    if c.starts_with(compact::SUMMARY_HEAD) {
        c = c.split_once("\n\n---\n\n").map(|(_, rest)| rest)?;
    }
    // The interface's note after /undo comes first.
    if c.starts_with("(Note: the user undid")
        && let Some((_, rest)) = c.split_once(")\n\n")
    {
        c = rest;
    }
    if [CHECK_NUDGE, FAILED_NUDGE, GARBLED_CALL].contains(&c)
        || c.starts_with(FAILED_NUDGE)
        || c.starts_with("The codemaster (a stronger model)")
        || (c.starts_with("Edit requests #") && c.contains("are still open"))
    {
        return None;
    }
    for marker in ["\n\n(From memory, notes that may apply:", "\n\n(Open edit requests from other agents:"] {
        if let Some(i) = c.find(marker) {
            c = &c[..i];
        }
    }
    let c = c.trim();
    (!c.is_empty()).then(|| c.to_string())
}

/// Runs the memory keeper on what a session did: it writes the notes worth keeping. Returns its
/// answer, or why it did not run.
pub async fn keep_memory(lead: &Agent, env: &Env, cancel: &CancellationToken) -> Result<String, String> {
    let mem = env.memory.clone().ok_or("memory is off")?;
    let role = env.roles.get("memory-keeper").cloned().ok_or("there is no memory-keeper role")?;
    // The session as the keeper needs it: requests, answers, and what was done.
    let mut t = String::new();
    for m in lead.messages.iter().skip(1) {
        match m.role {
            Role::User => {
                if let Some(w) = users_words(&m.content) {
                    t.push_str(&format!("\nUSER: {}\n", crimson_tools::shorten::line(&w, 2000)));
                }
            }
            Role::Assistant => {
                if !m.content.trim().is_empty() {
                    t.push_str(&format!("ASSISTANT: {}\n", crimson_tools::shorten::line(m.content.trim(), 1200)));
                }
                for c in &m.tool_calls {
                    t.push_str(&format!("  did: {}\n", crimson_tools::tools::title_of(&c.name, &c.arguments)));
                }
            }
            _ => {}
        }
    }
    if !t.contains("USER:") {
        return Err("nothing happened in this session".into());
    }
    let t = crimson_tools::shorten::head_tail(&t, 60, 200, 16_000).0;
    let existing: Vec<String> = mem.lock().await.notes().iter().take(60).map(|n| format!("- {}", n.label)).collect();
    let task = format!(
        "The session to learn from:\n{t}\n\nNotes already kept (replace one by writing a note with the same \
         title; do not repeat them):\n{}",
        if existing.is_empty() { "(none)".into() } else { existing.join("\n") }
    );
    let system = prompt::subagent(&role, &env.ws.platform, env.ws.root());
    let mut keeper = Agent::new("memory-keeper", &lead.model, system, &role.tools, lead.context_limit);
    keeper.max_rounds = 12;
    let before: std::collections::HashMap<String, u64> =
        mem.lock().await.notes().into_iter().map(|n| (n.label, n.updated)).collect();
    let end = keeper.turn(&task, env, cancel).await;
    // What was kept, from the notes themselves (the model's own summary of it is not reliable).
    let written: Vec<String> = mem
        .lock()
        .await
        .notes()
        .into_iter()
        .filter(|n| before.get(&n.label) != Some(&n.updated))
        .map(|n| n.label)
        .collect();
    match end {
        TurnEnd::Done(_) if written.is_empty() => Ok("nothing new to keep.".into()),
        TurnEnd::Done(_) => Ok(format!("kept {}.", written.join("; "))),
        TurnEnd::Stopped => Err("stopped".into()),
        TurnEnd::Failed(e) => Err(e),
        TurnEnd::RoundLimit => Err("it made too many calls".into()),
    }
}

struct Reply {
    message: Message,
    thinking: Option<String>,
    finish: Option<String>,
}

fn none_if_empty(s: String) -> Option<String> {
    if s.trim().is_empty() { None } else { Some(s) }
}

fn shorten(s: &str) -> String {
    crimson_tools::shorten::line(s, 160)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keeper_sees_only_what_the_user_typed() {
        assert_eq!(users_words("fix it\n\n(From memory, notes that may apply:\n- a: b)").as_deref(), Some("fix it"));
        assert_eq!(
            users_words(&format!("{}\nS\n\n---\n\nnext task", compact::SUMMARY_HEAD)).as_deref(),
            Some("next task")
        );
        assert_eq!(users_words("(Note: the user undid your changes from an earlier request, restoring a.py. Read files again before editing them.)\n\nagain").as_deref(), Some("again"));
        assert_eq!(users_words(CHECK_NUDGE), None);
        assert_eq!(users_words(GARBLED_CALL), None);
        assert_eq!(users_words("The codemaster (a stronger model) reviewed this session's changes:\nx"), None);
    }
}

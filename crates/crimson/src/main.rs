//! `crimson`: a terminal coding assistant for models served by Saarlet.

use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use clap::{Parser, Subcommand};
use crimson_agent::edits::EditQueue;
use crimson_agent::resume::Restored;
use crimson_agent::roles::{ProjectRoles, Roles};
use crimson_agent::trust::PermissionsPaths;
use crimson_agent::web::WebConfig;
use crimson_agent::{Agent, AgentEvent, CODING_TOOLS, Env, LEAD_TOOLS, SOLO_TOOLS, TurnEnd, prompt};
use crimson_api::discovery::{self, Places};
use crimson_api::{ChatEvent, ChatRequest, Client, Message, Piece, Role, ThinkSplitter};
use crimson_memory::{Embedder, Memory};
use crimson_session::{Event, Home, Project, Session};
use crimson_tools::{Fence, Mode, Permissions, Platform, Workspace};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "crimson", version, about = "A terminal coding assistant for models served by Saarlet")]
struct Args {
    /// The Saarlet node's address (default: SAARLET_URL, ~/.crimson/config.toml, the local node's
    /// config, then http://127.0.0.1:8080).
    #[arg(long, global = true)]
    url: Option<String>,
    /// The model to use (an id from `crimson models`).
    #[arg(long, short, global = true)]
    model: Option<String>,
    /// Do this request without the interface, then exit. "-" or no text with input piped in reads
    /// it from standard input. The answer goes to standard output, progress to standard error.
    #[arg(long, short)]
    prompt: Option<String>,
    /// What Crimson may do without asking: ask (nothing), auto-edit (edit files) or auto (edit files
    /// and run commands). Without the interface nothing can be asked, so what would be asked is
    /// refused. Default: [permissions] mode in ~/.crimson/config.toml, else ask.
    #[arg(long)]
    mode: Option<String>,
    /// The model's context window in tokens, for summarising long sessions (default: [chat] context
    /// in ~/.crimson/config.toml, else 32768).
    #[arg(long)]
    context: Option<usize>,
    /// Continue this project's latest session.
    #[arg(long = "continue", short = 'c', conflicts_with = "resume")]
    cont: bool,
    /// Continue a session of this project: its id (or the start of it) from `crimson sessions`.
    /// Without an id, lists them to pick one.
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    resume: Option<String>,
    /// Work alone: no subagents.
    #[arg(long)]
    no_agents: bool,
    /// No long-term memory: no project index, no notes read or written.
    #[arg(long)]
    no_memory: bool,
    /// With --prompt: just ask the model, with no tools and no project.
    #[arg(long)]
    no_tools: bool,
    /// With --prompt: print the model's thinking too (to standard error).
    #[arg(long)]
    show_thinking: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List the models the Saarlet node serves.
    Models,
    /// List this project's sessions, newest first.
    Sessions,
    /// Store a provider's API key in the system keychain (asks for it on the terminal).
    Key {
        /// The provider's name in ~/.crimson/providers.toml.
        provider: String,
    },
}

fn main() -> ExitCode {
    let args = Args::parse();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    match rt.block_on(run(args)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("crimson: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<ExitCode, String> {
    let places = Places::from_env();
    let (node, mut warnings) = match &args.url {
        Some(u) => (discovery::given(u), Vec::new()),
        None => discovery::find_node(&places),
    };
    let mut config = Config::load(&places);
    if args.no_agents {
        config.agents = false;
    }
    if args.no_memory {
        config.memory = false;
    }
    warnings.append(&mut config.warnings);
    let model = args.model.clone().or_else(|| config.model.clone());
    let client = Client::new(&node.url);

    if let Some(Command::Models) = args.command {
        for w in &warnings {
            eprintln!("crimson: {w}");
        }
        for m in client.models().await.map_err(|e| e.to_string())? {
            println!("{}", m.id);
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(Command::Sessions) = args.command {
        return list_sessions(&places);
    }
    if let Some(Command::Key { provider }) = &args.command {
        crimson_agent::codemaster::keychain_set(provider)?;
        eprintln!(
            "Stored. In ~/.crimson/providers.toml, give the provider named {provider} `keychain = true` to use it."
        );
        return Ok(ExitCode::SUCCESS);
    }

    let headless = args.prompt.is_some() || !std::io::stdin().is_terminal();
    let resume = if args.cont {
        Some(Resume::Latest)
    } else {
        args.resume.as_deref().map(|id| if id.is_empty() { Resume::Pick } else { Resume::Id(id.to_string()) })
    };
    if headless && matches!(resume, Some(Resume::Pick)) {
        return Err("--resume without an id needs the terminal; give the id (crimson sessions lists them)".into());
    }

    let mode = match args.mode.as_deref().or(config.mode.as_deref()) {
        Some(m) => {
            Mode::parse(m).ok_or_else(|| format!("unknown mode '{m}': the modes are ask, auto-edit and auto"))?
        }
        None => Mode::Ask,
    };
    if args.context.is_some() {
        config.context = args.context;
    }
    let mode_given = args.mode.is_some();

    if headless {
        for w in &warnings {
            eprintln!("crimson: {w}");
        }
        let prompt = match args.prompt.as_deref() {
            Some("-") | None => {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s).map_err(|e| format!("reading standard input: {e}"))?;
                s
            }
            Some(p) => p.to_string(),
        };
        if prompt.trim().is_empty() {
            return Err("the prompt is empty".into());
        }
        if args.no_tools {
            return once(&client, model, &prompt, args.show_thinking).await;
        }
        let resumed = match &resume {
            Some(r) => Some(find_session(&places, r)?),
            None => None,
        };
        let model = match model.or_else(|| resumed.as_ref().and_then(|r| r.1.model.clone())) {
            Some(m) => m,
            None => only_model(&client).await?,
        };
        let s = setup(&places, &client, &model, (mode, mode_given), false, resumed, &config)?;
        for w in &s.warnings {
            eprintln!("crimson: {w}");
        }
        return headless_turn(s, &prompt, args.show_thinking, &config).await;
    }

    let resumed = match &resume {
        Some(r) => Some(find_session(&places, r)?),
        None => None,
    };
    let model = model.or_else(|| resumed.as_ref().and_then(|r| r.1.model.clone()));
    let s = setup(&places, &client, model.as_deref().unwrap_or(""), (mode, mode_given), true, resumed, &config)?;
    let mut all_warnings = warnings;
    all_warnings.extend(s.warnings);
    let embedding = start_embedding(&s.env, config.embedding_model.clone());
    crimson_tui::run(crimson_tui::Options {
        client,
        source: node.source.to_string(),
        warnings: all_warnings,
        notices: s.notices,
        agent: s.agent,
        env: s.env,
        events: s.events,
        session: s.session.clone(),
        history: s.history,
        keeper: config.keeper,
        codemaster_choice: s.codemaster_choice.clone(),
    })
    .await
    .map_err(|e| format!("terminal: {e}"))?;
    if let Some(h) = embedding {
        h.abort();
    }
    let _ = s.session.lock().unwrap().append(&Event::End { time: crimson_session::time::now() });
    Ok(ExitCode::SUCCESS)
}

/// `~/.crimson/config.toml`.
struct Config {
    model: Option<String>,
    context: Option<usize>,
    mode: Option<String>,
    /// The lead can give tasks to subagents (`[agents] enabled`, default true).
    agents: bool,
    /// Subagents at once (`[agents] parallel`, default 2).
    parallel: usize,
    web: Option<WebConfig>,
    /// Long-term memory (`[memory] enabled`, default true).
    memory: bool,
    /// `[memory] embedding_model`: else the node's embedding model is found by itself.
    embedding_model: Option<String>,
    /// Run the memory keeper at the end of a session (`[memory] keeper`, default true).
    keeper: bool,
    warnings: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            model: None,
            context: None,
            mode: None,
            agents: true,
            parallel: 2,
            web: None,
            memory: true,
            embedding_model: None,
            keeper: true,
            warnings: Vec::new(),
        }
    }
}

impl Config {
    fn load(places: &Places) -> Config {
        let Some(path) = places.crimson_dir().map(|d| d.join("config.toml")) else { return Config::default() };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => return Config::default(),
        };
        let t = match text.parse::<toml::Table>() {
            Ok(t) => t,
            Err(e) => {
                return Config {
                    warnings: vec![format!("ignored {}: {}", path.display(), e.message())],
                    ..Config::default()
                };
            }
        };
        let get = |table: &str, key: &str| t.get(table).and_then(|v| v.get(key)).cloned();
        Config {
            model: get("chat", "model").and_then(|v| v.as_str().map(str::to_string)),
            context: get("chat", "context").and_then(|v| v.as_integer()).map(|n| n.max(1024) as usize),
            mode: get("permissions", "mode").and_then(|v| v.as_str().map(str::to_string)),
            agents: get("agents", "enabled").and_then(|v| v.as_bool()).unwrap_or(true),
            parallel: get("agents", "parallel")
                .and_then(|v| v.as_integer())
                .map(|n| n.clamp(1, 16) as usize)
                .unwrap_or(2),
            web: t.get("web").filter(|_| get("web", "enabled").and_then(|v| v.as_bool()).unwrap_or(true)).map(|_| {
                WebConfig {
                    searxng: get("web", "searxng").and_then(|v| v.as_str().map(str::to_string)),
                    allow_private: get("web", "allow_private").and_then(|v| v.as_bool()).unwrap_or(false),
                    cache_dir: None,
                }
            }),
            memory: get("memory", "enabled").and_then(|v| v.as_bool()).unwrap_or(true),
            embedding_model: get("memory", "embedding_model").and_then(|v| v.as_str().map(str::to_string)),
            keeper: get("memory", "keeper").and_then(|v| v.as_bool()).unwrap_or(true),
            warnings: Vec::new(),
        }
    }
}

async fn only_model(client: &Client) -> Result<String, String> {
    let models = client.models().await.map_err(|e| e.to_string())?;
    match models.as_slice() {
        [only] => Ok(only.id.clone()),
        [] => Err("the node serves no models".into()),
        many => {
            let ids: Vec<&str> = many.iter().map(|m| m.id.as_str()).collect();
            Err(format!("the node serves several models; pick one with --model: {}", ids.join(", ")))
        }
    }
}

enum Resume {
    Latest,
    Pick,
    Id(String),
}

/// This project's sessions, newest first, and the Crimson home.
fn project_sessions(places: &Places) -> Result<(Home, Vec<crimson_session::Meta>), String> {
    let cwd = std::env::current_dir().map_err(|e| format!("the current folder: {e}"))?;
    let home = Home::new(places.crimson_dir().ok_or("no home folder")?);
    // Only read the project file here: a project without one has no sessions yet.
    let root = cwd.ancestors().find(|a| a.join(".git").exists()).unwrap_or(&cwd).to_path_buf();
    let id = std::fs::read_to_string(root.join(".crimson").join("project.toml"))
        .ok()
        .and_then(|s| s.parse::<toml::Table>().ok())
        .and_then(|t| t.get("id").and_then(|v| v.as_str()).map(str::to_string));
    let sessions = id.map(|id| crimson_session::list_sessions(&home, &id)).unwrap_or_default();
    Ok((home, sessions))
}

fn list_sessions(places: &Places) -> Result<ExitCode, String> {
    let (_, sessions) = project_sessions(places)?;
    if sessions.is_empty() {
        println!("No sessions in this project yet.");
    }
    for m in sessions {
        let when = m.updated.get(..16).unwrap_or(&m.updated).replace('T', " ");
        println!("{}  {when}  {:<20}  {}", m.id, m.model, m.title);
    }
    Ok(ExitCode::SUCCESS)
}

/// The session to continue: its folder, its replayed conversation, and its log.
fn find_session(places: &Places, which: &Resume) -> Result<(PathBuf, Restored, Vec<Event>), String> {
    let (home, sessions) = project_sessions(places)?;
    if sessions.is_empty() {
        return Err("this project has no sessions to continue".into());
    }
    let meta = match which {
        Resume::Latest => sessions[0].clone(),
        Resume::Id(id) => {
            let found: Vec<_> = sessions.iter().filter(|m| m.id.starts_with(id.as_str())).collect();
            match found.as_slice() {
                [one] => (*one).clone(),
                [] => return Err(format!("no session '{id}' in this project (crimson sessions lists them)")),
                _ => return Err(format!("'{id}' matches several sessions; give more of the id")),
            }
        }
        Resume::Pick => {
            let shown: Vec<_> = sessions.iter().take(20).collect();
            for (i, m) in shown.iter().enumerate() {
                let when = m.updated.get(..16).unwrap_or(&m.updated).replace('T', " ");
                eprintln!("{:>3}. {when}  {}", i + 1, if m.title.is_empty() { "(no prompt)" } else { &m.title });
            }
            eprint!("Continue which session? [1] ");
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
            let n = answer.trim().parse::<usize>().unwrap_or(1);
            (*shown.get(n.saturating_sub(1)).ok_or("no such session")?).clone()
        }
    };
    let dir = home.sessions_dir(&meta.project_id).join(&meta.id);
    let events =
        crimson_session::read_events(&dir.join("events.jsonl")).map_err(|e| format!("{}: {e}", dir.display()))?;
    let restored = crimson_agent::resume::restore(&events, "lead");
    Ok((dir, restored, events))
}

/// Everything an agent needs, for the interface or a headless run.
struct Setup {
    agent: Agent,
    env: Env,
    events: mpsc::UnboundedReceiver<AgentEvent>,
    session: Arc<Mutex<Session>>,
    warnings: Vec<String>,
    notices: Vec<String>,
    /// A resumed session's log.
    history: Vec<Event>,
    codemaster_choice: Option<PathBuf>,
}

fn setup(
    places: &Places,
    client: &Client,
    model: &str,
    (mode, mode_given): (Mode, bool),
    interactive: bool,
    resumed: Option<(PathBuf, Restored, Vec<Event>)>,
    config: &Config,
) -> Result<Setup, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("the current folder: {e}"))?;
    let mut project = Project::open(&cwd).map_err(|e| format!("opening the project at {}: {e}", cwd.display()))?;
    let mut notices = Vec::new();
    if let Some(other) = project.maybe_copy_of.clone() {
        let copy = if interactive {
            eprint!(
                "This folder looks like a copy of {} (it has the same project id).\n\
                 Treat it as a separate project with its own sessions? [Y/n] ",
                other.display()
            );
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
            !answer.trim().eq_ignore_ascii_case("n")
        } else {
            true
        };
        if copy {
            project.make_copy().map_err(|e| e.to_string())?;
            notices
                .push(format!("This folder is a copy of {}: it has its own project id and sessions.", other.display()));
        } else {
            project.confirm_moved().map_err(|e| e.to_string())?;
        }
    }
    let home = Home::new(places.crimson_dir().ok_or("no home folder to keep Crimson's sessions in")?);
    let (mut session, restored, history) = match resumed {
        Some((dir, restored, history)) => {
            let (s, _) = Session::open(&dir).map_err(|e| format!("opening the session {}: {e}", dir.display()))?;
            (s, Some(restored), history)
        }
        None => (
            Session::create(&home, &project, model).map_err(|e| format!("creating the session: {e}"))?,
            None,
            Vec::new(),
        ),
    };
    let mode = match restored.as_ref().and_then(|r| r.mode.as_deref()).and_then(Mode::parse) {
        Some(m) if !mode_given => m,
        _ => mode,
    };
    let _ = session.append(&Event::Start {
        time: crimson_session::time::now(),
        project_path: project.root.display().to_string(),
        version: env!("CARGO_PKG_VERSION").into(),
        model: model.into(),
        mode: mode.label().into(),
    });
    let paths = PermissionsPaths::new(&project.local_dir(), &home.project_dir(&project.id));
    let (file, warning) = paths.load();
    let mut warnings: Vec<String> = warning.into_iter().collect();
    let platform = Platform::detect();
    let ws = Workspace::new(
        Fence::new(&project.root).map_err(|e| e.to_string())?,
        platform.clone(),
        Some(session.output_dir()),
    );
    notices.push(format!("Project {} · mode {} · session {}", project.root.display(), mode.label(), session.id));
    let (tx, rx) = mpsc::unbounded_channel();
    let mut env = Env::new(client.clone(), ws, Permissions { mode, commands: file.commands }, tx, interactive);
    env.permissions_file = Some(paths);
    env.session = Some(Arc::new(Mutex::new(session)));
    let mut project_roles = ProjectRoles::new(&project.local_dir(), &home.project_dir(&project.id));
    project_roles.user_dir = Some(home.dir.join("roles"));
    let roles = Roles::load(project_roles.user_dir.as_deref(), Some(&project_roles));
    warnings.extend(roles.warnings.iter().cloned());
    env.roles = Arc::new(roles);
    env.project_roles = Some(project_roles);
    env.slots = Arc::new(tokio::sync::Semaphore::new(config.parallel.max(1)));
    env.web = config.web.clone().map(|mut w| {
        w.cache_dir = Some(home.dir.join("cache").join("web"));
        w
    });
    *env.edits.lock().unwrap() = EditQueue::from_events(&history);
    if config.memory {
        match Memory::open(&project.root, &home.project_dir(&project.id).join("memory"), Some(&home.dir.join("memory")))
        {
            Ok(mut m) => {
                // The code graph first (fast, local), so memory answers from the first turn.
                if let Err(e) = m.index_code() {
                    warnings.push(format!("memory: {e}"));
                }
                env.memory = Some(Arc::new(tokio::sync::Mutex::new(m)));
            }
            Err(e) => warnings.push(format!("memory is off: {e}")),
        }
    }
    let (tools, system) = if config.agents {
        (LEAD_TOOLS, prompt::lead(&platform, &project.root) + &prompt::delegation(&env.roles))
    } else if config.memory {
        (SOLO_TOOLS, prompt::lead(&platform, &project.root))
    } else {
        (CODING_TOOLS, prompt::lead(&platform, &project.root))
    };
    let mut agent = Agent::new("lead", model, system, tools, config.context.unwrap_or(32768));
    if let Some(r) = restored {
        if r.repaired > 0 {
            notices.push(format!(
                "The session had ended in the middle of a request: {} tool call{} did not run.",
                r.repaired,
                if r.repaired == 1 { "" } else { "s" }
            ));
        }
        agent.restore(r.messages);
    }
    let session = env.session.clone().expect("session");
    // The codemaster: on when configured, unless turned off for this project; one outside the
    // network only after the user agreed for this project.
    let choice_path = home.project_dir(&project.id).join("codemaster.toml");
    match crimson_agent::codemaster::load_providers(&home.dir.join("providers.toml"))
        .and_then(|p| crimson_agent::codemaster::Codemaster::from_providers(&p))
    {
        Ok(Some(cm)) => {
            let choice = crimson_agent::codemaster::ProjectChoice::load(&choice_path);
            let consented = !cm.hosted || choice.consented.contains(&cm.name);
            let on = !choice.off && consented;
            if on {
                notices.push(format!("{} reviews plans and changes (/codemaster).", cm.label()));
            } else if !choice.off {
                notices.push(format!(
                    "Codemaster {} is outside your network, so it is off until you agree to send it this project's \
                     code: /codemaster allow.",
                    cm.name
                ));
            }
            env.codemaster_on.store(on, std::sync::atomic::Ordering::Relaxed);
            env.codemaster = Some(Arc::new(cm));
        }
        Ok(None) => {}
        Err(e) => warnings.push(format!("codemaster: {e}")),
    }
    Ok(Setup { agent, env, events: rx, session, warnings, notices, history, codemaster_choice: Some(choice_path) })
}

/// Finds the embedding model, then embeds the project in the background, a chunk at a time.
fn start_embedding(env: &Env, configured: Option<String>) -> Option<tokio::task::JoinHandle<()>> {
    let mem = env.memory.clone()?;
    let client = env.client.clone();
    Some(tokio::spawn(async move {
        let e = Embedder::find(&client, configured.as_deref()).await;
        if mem.lock().await.set_embedder(e).is_err() {
            return;
        }
        // A chunk at a time, without holding the memory during the requests, so recall and
        // memory_query are not kept waiting on a large project.
        loop {
            let (todo, embedder) = {
                let m = mem.lock().await;
                (m.pending_embeddings(128), m.embedder.clone())
            };
            let Some(embedder) = embedder else { break };
            if todo.is_empty() {
                break;
            }
            for global in [false, true] {
                let part: Vec<&(bool, u64, String)> = todo.iter().filter(|t| t.0 == global).collect();
                if part.is_empty() {
                    continue;
                }
                let texts: Vec<String> = part.iter().map(|t| t.2.clone()).collect();
                let Ok(vecs) = embedder.embed(&texts).await else { return };
                let vectors = part.iter().map(|t| t.1).zip(vecs).collect();
                if mem.lock().await.store_vectors(global, vectors).is_err() {
                    return;
                }
            }
        }
    }))
}

/// One request without the interface: progress to standard error, the answer to standard output.
async fn headless_turn(s: Setup, prompt: &str, show_thinking: bool, config: &Config) -> Result<ExitCode, String> {
    let Setup { mut agent, env, mut events, session, .. } = s;
    // Recall needs the embedder; embedding the project goes on in the background.
    if let Some(mem) = &env.memory {
        let e = Embedder::find(&env.client, config.embedding_model.as_deref()).await;
        let _ = mem.lock().await.set_embedder(e);
    }
    let embedding = start_embedding(&env, config.embedding_model.clone());
    session.lock().unwrap().begin_turn();
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            c.cancel();
        }
    });
    let printer = tokio::spawn(async move {
        let mut thinking_open = false;
        let mut titles = std::collections::HashMap::new();
        while let Some(ev) = events.recv().await {
            match &ev {
                AgentEvent::Thinking { delta, .. } if show_thinking => {
                    eprint!("{delta}");
                    thinking_open = true;
                }
                AgentEvent::Reply { .. } | AgentEvent::ToolStart { .. } if thinking_open => {
                    eprintln!();
                    thinking_open = false;
                }
                _ => {}
            }
            if let AgentEvent::ToolStart { id, title, .. } = &ev {
                titles.insert(id.clone(), title.clone());
            }
            if let AgentEvent::ToolDone { id, summary, error: true, .. } = &ev {
                let title = titles.get(id).cloned().unwrap_or_default();
                let summary = summary.lines().next().unwrap_or("");
                if summary.starts_with("$ ") {
                    eprintln!("✗ {summary}");
                } else {
                    eprintln!("✗ {title} — {summary}");
                }
                continue;
            }
            match ev_line(&ev) {
                Some(l) => eprintln!("{l}"),
                None => continue,
            }
        }
    });
    let end = agent.turn(prompt, &env, &cancel).await;
    if let Some(h) = embedding {
        h.abort();
    }
    // No memory keeper here: one request rarely says anything to keep, and when it does ("remember
    // that…") the lead writes the note itself.
    drop(env);
    let _ = printer.await;
    let _ = session.lock().unwrap().append(&Event::End { time: crimson_session::time::now() });
    match end {
        TurnEnd::Done(answer) => {
            println!("{}", answer.trim_end());
            Ok(ExitCode::SUCCESS)
        }
        TurnEnd::Stopped => Err("stopped".into()),
        TurnEnd::Failed(e) => Err(e),
        TurnEnd::RoundLimit => Err("too many tool calls without an answer".into()),
    }
}

/// A line of progress for standard error.
fn ev_line(ev: &AgentEvent) -> Option<String> {
    match ev {
        AgentEvent::ToolDone { summary, error: false, .. } => Some(format!("● {summary}")),
        AgentEvent::ToolDone { summary, error: true, .. } => Some(format!("✗ {summary}")),
        AgentEvent::Notice { text, .. } => Some(format!("crimson: {text}")),
        AgentEvent::Advice { from, about, text } => Some(format!("Codemaster {from} on {about}:\n{text}")),
        AgentEvent::Todo { items, .. } => Some(
            items
                .iter()
                .map(|t| format!("{} {}", if t.done { "☑" } else { "☐" }, t.text))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

/// One prompt, answer to standard output.
async fn once(client: &Client, model: Option<String>, prompt: &str, show_thinking: bool) -> Result<ExitCode, String> {
    let model = match model {
        Some(m) => m,
        None => only_model(client).await?,
    };
    let req = ChatRequest { model, messages: vec![Message::new(Role::User, prompt)], ..Default::default() };
    let mut stream = client.chat(&req).await.map_err(|e| e.to_string())?;
    let mut split = ThinkSplitter::new();
    // To a terminal the answer streams. To a file or another program it is printed at the end, so
    // that thinking a template opened (no `<think>`, only a `</think>`) never reaches the output.
    let live = std::io::stdout().is_terminal();
    let mut answer = String::new();
    let mut finish = None;
    let handle = |pieces: Vec<Piece>, answer: &mut String| {
        for p in pieces {
            match p {
                Piece::Text(t) => {
                    if live {
                        print!("{t}");
                        let _ = std::io::stdout().flush();
                    }
                    answer.push_str(&t);
                }
                Piece::Thinking(t) => {
                    if show_thinking {
                        eprint!("{t}");
                    }
                }
                Piece::WasThinking => {
                    if show_thinking && !live {
                        eprint!("{answer}");
                    }
                    if live {
                        eprintln!("\n[crimson: the text above was the model's thinking]");
                    }
                    answer.clear();
                }
            }
        }
    };
    while let Some(ev) = stream.next().await {
        match ev.map_err(|e| e.to_string())? {
            ChatEvent::Delta(d) => handle(split.push(&d), &mut answer),
            ChatEvent::Finish(f) => finish = Some(f),
            ChatEvent::Usage(_) | ChatEvent::ToolCall(_) => {}
        }
    }
    handle(split.finish(), &mut answer);
    if !live {
        print!("{answer}");
    }
    if !answer.ends_with('\n') {
        println!();
    }
    if finish.as_deref() == Some("length") {
        eprintln!("crimson: the reply was cut off at the length limit");
    }
    Ok(ExitCode::SUCCESS)
}

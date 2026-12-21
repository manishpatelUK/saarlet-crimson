//! Crimson's terminal interface.

pub mod app;
pub mod markdown;
pub mod view;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::{Action, App};
use crimson_agent::{Agent, AgentEvent, Env, TurnEnd};
use crimson_api::{ApiError, Client, Health, Model};
use crimson_session::{Event as LogEvent, Session};
use futures_util::StreamExt;
use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, Event, EventStream};
use ratatui::crossterm::execute;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// What the interface starts with.
pub struct Options {
    pub client: Client,
    /// Where the node's address came from, for the first notice.
    pub source: String,
    /// Problems found before starting, shown first.
    pub warnings: Vec<String>,
    /// Shown after them (the project, the session).
    pub notices: Vec<String>,
    pub agent: Agent,
    /// The agent's environment; its `events` sender feeds `events`.
    pub env: Env,
    pub events: mpsc::UnboundedReceiver<AgentEvent>,
    pub session: Arc<Mutex<Session>>,
    /// A resumed session's log, shown first.
    pub history: Vec<crimson_session::Event>,
    /// Run the memory keeper when quitting after a session that did something.
    pub keeper: bool,
    /// Where the project's codemaster choice is kept (`/codemaster on|off|allow`).
    pub codemaster_choice: Option<std::path::PathBuf>,
}

/// Messages from background tasks to the interface.
enum Msg {
    Health(Result<Health, ApiError>),
    Models(Result<Vec<Model>, ApiError>, bool),
    /// A turn ended; the agent comes back.
    TurnEnd(Box<Agent>, TurnEnd),
    /// The memory keeper finished (on quit).
    Kept(Result<String, String>),
    /// The codemaster's review for `/review`.
    Reviewed(Result<String, String>),
}

/// Runs the interface until the user quits.
pub async fn run(opts: Options) -> std::io::Result<()> {
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let r = event_loop(&mut terminal, opts).await;
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    r
}

async fn event_loop(terminal: &mut ratatui::DefaultTerminal, opts: Options) -> std::io::Result<()> {
    let Options {
        client,
        source,
        warnings,
        notices,
        agent,
        mut env,
        mut events,
        session,
        history,
        keeper,
        codemaster_choice,
    } = opts;
    let model = (!agent.model.is_empty()).then(|| agent.model.clone());
    let mode = env.permissions.lock().unwrap().mode;
    let mut app = App::new(client.base().to_string(), model, mode, agent.context_limit);
    if env.codemaster_on.load(std::sync::atomic::Ordering::Relaxed) {
        app.codemaster = env.codemaster.as_ref().map(|c| c.label());
    }
    app.history(&history, &agent.id);
    app.edits_open = env.edits.lock().unwrap().open().len();
    app.notice(format!("Saarlet node {} (from {source}).", client.base()));
    for n in notices {
        app.notice(n);
    }
    for w in warnings {
        app.error(w);
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    spawn_startup(&client, &tx);

    let mut term_events = EventStream::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    let mut tick = 0usize;
    // The agent is here between turns and in its task during one.
    let mut agent = Some(Box::new(agent));
    let mut cancel = CancellationToken::new();
    // Told to the model with the next prompt (an undo it should know about).
    let mut note: Option<String> = None;
    let mut quitting = false;
    // Turns done in this run (the keeper runs only if there were some).
    let mut turns = 0usize;
    let mut keeping = false;

    loop {
        terminal.draw(|f| view::draw(f, &mut app, tick))?;
        let action = tokio::select! {
            ev = term_events.next() => match ev {
                Some(Ok(Event::Key(k))) => app.on_key(k),
                Some(Ok(Event::Paste(s))) => { app.on_paste(&s); Action::None }
                Some(Ok(_)) => Action::None,
                Some(Err(e)) => return Err(e),
                None => Action::Quit,
            },
            Some(ev) = events.recv() => {
                app.on_agent(ev);
                // Take what else is waiting before drawing again: streaming stays cheap.
                while let Ok(ev) = events.try_recv() {
                    app.on_agent(ev);
                }
                Action::None
            }
            Some(msg) = rx.recv() => {
                let mut next = Action::None;
                match msg {
                    Msg::Reviewed(Ok(advice)) => {
                        next = Action::Send(format!(
                            "The codemaster (a stronger model) reviewed this session's changes:\n{advice}\n\nWeigh each \
                             point: fix what is right and check it; then say which points you did not take and why."
                        ));
                    }
                    Msg::Reviewed(Err(e)) => {
                        app.busy = false;
                        app.error(format!("Review: {e}"));
                    }
                    Msg::Health(Ok(h)) => {
                        app.serving = Some(h.serving);
                        if !h.serving {
                            app.error(format!(
                                "The node is up but not serving{}.",
                                h.message.map(|m| format!(": {m}")).unwrap_or_default()
                            ));
                        }
                    }
                    Msg::Health(Err(e)) => {
                        app.serving = Some(false);
                        app.error(format!("{e}. Start a node (saarlet start), or set SAARLET_URL, then type /models."));
                    }
                    Msg::Models(Ok(m), announce) => {
                        if let Some(id) = app.set_models(m, announce) {
                            set_model(&mut agent, &session, &id);
                        }
                    }
                    Msg::Models(Err(e), _) => app.error(e.to_string()),
                    Msg::Kept(r) => {
                        match r {
                            Ok(a) if !a.trim().is_empty() => app.notice(format!("Memory: {}", a.trim())),
                            Ok(_) => {}
                            Err(e) => app.notice(format!("Memory keeper: {e}")),
                        }
                        terminal.draw(|f| view::draw(f, &mut app, tick))?;
                        return Ok(());
                    }
                    Msg::TurnEnd(a, end) => {
                        turns += 1;
                        while let Ok(ev) = events.try_recv() {
                            app.on_agent(ev);
                        }
                        app.on_turn_end(&end);
                        // A model picked during the turn applies from the next one.
                        let mut a = a;
                        if let Some(m) = &app.model {
                            a.model = m.clone();
                        }
                        agent = Some(a);
                        if quitting
                            && !start_keeper(keeper && turns > 0, &mut keeping, &agent, &env, &cancel, &tx, &mut app)
                        {
                            return Ok(());
                        }
                    }
                }
                next
            }
            _ = ticker.tick() => {
                tick += 1;
                Action::None
            }
        };
        match action {
            Action::None => {}
            Action::Quit | Action::Stop if keeping => {
                // Skip the keeper.
                cancel.cancel();
                return Ok(());
            }
            Action::Quit => {
                if agent.is_some() {
                    cancel = CancellationToken::new();
                    if !start_keeper(keeper && turns > 0, &mut keeping, &agent, &env, &cancel, &tx, &mut app) {
                        return Ok(());
                    }
                    continue;
                }
                // Let the turn end cleanly (its conversation and log stay whole), then quit.
                quitting = true;
                cancel.cancel();
            }
            Action::Stop => cancel.cancel(),
            Action::RefreshModels => {
                let (c, tx) = (client.clone(), tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(Msg::Health(c.health().await));
                    let _ = tx.send(Msg::Models(c.models().await, true));
                });
            }
            Action::Model(id) => set_model(&mut agent, &session, &id),
            Action::Mode(m) => {
                env.permissions.lock().unwrap().mode = m;
                let _ = session.lock().unwrap().append(&LogEvent::Mode { mode: m.label().into() });
                app.notice(format!("Mode: {}.", mode_help(m)));
            }
            Action::Trust => {
                if let Some(p) = &env.permissions_file {
                    match p.trust() {
                        Ok(()) => {
                            let (f, _) = p.load();
                            let n = f.commands.allow.len();
                            env.permissions.lock().unwrap().commands = f.commands;
                            app.notice(format!("Trusted {} ({n} allowed command prefixes).", p.file.display()));
                        }
                        Err(e) => app.error(format!("Could not record the trust: {e}")),
                    }
                }
                if let Some(r) = &env.project_roles {
                    match r.trust() {
                        Ok(()) => {
                            let roles = r.reload();
                            app.notice(format!(
                                "Trusted the project's roles in {}; the roles are now: {}.",
                                r.dir.display(),
                                roles.roles.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ")
                            ));
                            env.roles = Arc::new(roles);
                        }
                        Err(e) => app.error(format!("Could not record the trust: {e}")),
                    }
                }
            }
            Action::Memory => match &env.memory {
                None => app.notice("Memory is off."),
                Some(m) => {
                    let notes = m.lock().await.notes();
                    if notes.is_empty() {
                        app.notice("No notes in memory yet. /remember <fact> keeps one; the memory keeper writes them at the end of a session.");
                    } else {
                        let lines: Vec<String> = notes
                            .iter()
                            .map(|n| format!("  {} — {}", n.label, crimson_tools::shorten::line(&n.text, 140)))
                            .collect();
                        app.notice(format!("Notes in memory ({}):\n{}", notes.len(), lines.join("\n")));
                    }
                }
            },
            Action::Forget(title) => match &env.memory {
                None => app.notice("Memory is off."),
                Some(m) => match m.lock().await.forget(&title) {
                    Ok(true) => app.notice(format!("Forgot \"{title}\".")),
                    Ok(false) => app.error(format!("No note titled \"{title}\" (/memory lists them).")),
                    Err(e) => app.error(e),
                },
            },
            Action::Codemaster(arg) => codemaster_command(&arg, &env, codemaster_choice.as_deref(), &mut app),
            Action::Review => {
                app.entries.push(app::Entry::User("/review".into()));
                app.busy = true;
                let task: Vec<String> = app
                    .entries
                    .iter()
                    .filter_map(|e| match e {
                        app::Entry::User(t) if !t.starts_with('/') => Some(format!("- {t}")),
                        _ => None,
                    })
                    .collect();
                let (env, tx, diff) = (env.clone(), tx.clone(), app.diff_text());
                cancel = CancellationToken::new();
                let c = cancel.clone();
                tokio::spawn(async move {
                    let r = crimson_agent::review_session(&env, &task.join("\n"), &diff, &c).await;
                    let _ = tx.send(Msg::Reviewed(r));
                });
            }
            Action::Edits => {
                let q = env.edits.lock().unwrap().clone();
                if q.items.is_empty() {
                    app.notice("No edit requests in this session.");
                } else {
                    let lines: Vec<String> = q
                        .items
                        .iter()
                        .map(|r| {
                            let state = match &r.state {
                                crimson_agent::edits::EditState::Open => "open".to_string(),
                                crimson_agent::edits::EditState::Done { by, note } => format!("done by {by}: {note}"),
                                crimson_agent::edits::EditState::Declined { by, reason } => {
                                    format!("declined by {by}: {reason}")
                                }
                            };
                            format!("  {}\n      {state}", r.line())
                        })
                        .collect();
                    app.notice(format!("Edit requests:\n{}", lines.join("\n")));
                }
            }
            Action::Undo => {
                let r = session.lock().unwrap().undo();
                match r {
                    Ok((turn, files)) => {
                        app.reread(&files);
                        app.notice(format!("Undid turn {turn}: restored {}.", files.join(", ")));
                        note = Some(format!(
                            "(Note: the user undid your changes from an earlier request, restoring {}. Read files again before editing them.)",
                            files.join(", ")
                        ));
                    }
                    Err(e) => app.notice(e),
                }
            }
            Action::Send(text) => {
                let Some(mut a) = agent.take() else {
                    app.notice("Crimson is still working.");
                    continue;
                };
                session.lock().unwrap().begin_turn();
                let prompt = match note.take() {
                    Some(n) => format!("{n}\n\n{text}"),
                    None => text,
                };
                cancel = CancellationToken::new();
                let (env, tx, c) = (env.clone(), tx.clone(), cancel.clone());
                tokio::spawn(async move {
                    let end = a.turn(&prompt, &env, &c).await;
                    let _ = tx.send(Msg::TurnEnd(a, end));
                });
            }
        }
    }
}

/// `/codemaster`, `/codemaster on|off|allow|last`.
fn codemaster_command(arg: &str, env: &Env, choice_path: Option<&std::path::Path>, app: &mut App) {
    use crimson_agent::codemaster::ProjectChoice;
    use std::sync::atomic::Ordering;
    let Some(cm) = env.codemaster.clone() else {
        return app.notice(
            "No codemaster is configured. Add one to ~/.crimson/providers.toml:\n  [[provider]]\n  name = \"big\"\n  \
             url = \"http://gpu-box:8080\"\n  model = \"qwen3-32b\"\n  codemaster = true",
        );
    };
    let on = env.codemaster_on.load(Ordering::Relaxed);
    let mut choice = choice_path.map(ProjectChoice::load).unwrap_or_default();
    let save = |c: &ProjectChoice| choice_path.map(|p| c.save(p)).transpose().map(|_| ()).map_err(|e| e.to_string());
    let where_ = if cm.hosted { "outside your network" } else { "inside your network" };
    match arg {
        "" => app.notice(format!(
            "Codemaster {} ({}, {where_}): {}. It reviews the lead's plans, changes across {} or more files, and \
             the session on /review. /codemaster on|off|last.",
            cm.name,
            cm.model,
            if on { "on" } else { "off" },
            4
        )),
        "last" => match cm.last.lock().unwrap().clone() {
            Some(t) => app.notice(format!("What was last sent to the codemaster:\n{t}")),
            None => app.notice("Nothing has been sent to the codemaster in this session."),
        },
        "off" => {
            choice.off = true;
            env.codemaster_on.store(false, Ordering::Relaxed);
            app.codemaster = None;
            match save(&choice) {
                Ok(()) => app.notice("Codemaster off for this project."),
                Err(e) => app.error(e),
            }
        }
        "on" | "allow" => {
            if cm.hosted && !choice.consented.contains(&cm.name) && arg != "allow" {
                return app.error(format!(
                    "{} is {where_}: when on, it is sent this project's task, plans, diffs and file names. \
                     /codemaster allow agrees to that for this project and turns it on.",
                    cm.name
                ));
            }
            if cm.hosted && !choice.consented.contains(&cm.name) {
                choice.consented.push(cm.name.clone());
            }
            choice.off = false;
            env.codemaster_on.store(true, Ordering::Relaxed);
            app.codemaster = Some(cm.label());
            match save(&choice) {
                Ok(()) => app.notice(format!("Codemaster {} on for this project.", cm.name)),
                Err(e) => app.error(e),
            }
        }
        other => app.error(format!("/codemaster {other}: say on, off, allow or last.")),
    }
}

/// Starts the memory keeper on quit, if wanted; false when there is nothing to do.
fn start_keeper(
    wanted: bool,
    keeping: &mut bool,
    agent: &Option<Box<Agent>>,
    env: &Env,
    cancel: &CancellationToken,
    tx: &mpsc::UnboundedSender<Msg>,
    app: &mut App,
) -> bool {
    let Some(a) = agent else { return false };
    if !wanted || env.memory.is_none() || *keeping {
        return false;
    }
    *keeping = true;
    app.notice("Keeping what is worth remembering from this session… (Esc skips)");
    app.busy = true;
    // The keeper works on a copy of the conversation.
    let mut copy = Agent::new(&a.id, &a.model, String::new(), &[], a.context_limit);
    copy.messages = a.messages.clone();
    let (env, cancel, tx) = (env.clone(), cancel.clone(), tx.clone());
    tokio::spawn(async move {
        let r = crimson_agent::keep_memory(&copy, &env, &cancel).await;
        let _ = tx.send(Msg::Kept(r));
    });
    true
}

fn mode_help(m: crimson_tools::Mode) -> &'static str {
    use crimson_tools::Mode;
    match m {
        Mode::Ask => "ask — Crimson asks before each edit and command",
        Mode::AutoEdit => "auto-edit — edits apply without asking; commands still ask",
        Mode::Auto => "auto — edits and commands run without asking (risky commands still ask)",
    }
}

fn set_model(agent: &mut Option<Box<Agent>>, session: &Arc<Mutex<Session>>, id: &str) {
    if let Some(a) = agent {
        a.model = id.to_string();
    }
    let _ = session.lock().unwrap().append(&LogEvent::Model { model: id.to_string() });
}

fn spawn_startup(client: &Client, tx: &mpsc::UnboundedSender<Msg>) {
    let (c, tx) = (client.clone(), tx.clone());
    tokio::spawn(async move {
        let h = c.health().await;
        let reachable = h.is_ok();
        let _ = tx.send(Msg::Health(h));
        if reachable {
            let _ = tx.send(Msg::Models(c.models().await, false));
        }
    });
}

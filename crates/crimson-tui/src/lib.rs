//! Crimson's terminal interface.

pub mod app;
pub mod markdown;
pub mod view;

use std::time::Duration;

use app::{Action, App};
use crimson_api::{ApiError, ChatRequest, Client, Health, Model};
use futures_util::StreamExt;
use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, Event, EventStream};
use ratatui::crossterm::execute;
use tokio::sync::mpsc;

/// What the interface starts with.
pub struct Options {
    pub client: Client,
    /// Where the node's address came from, for the first notice.
    pub source: String,
    pub model: Option<String>,
    /// Problems found before starting (config files), shown first.
    pub warnings: Vec<String>,
}

/// Messages from background tasks to the interface.
enum Msg {
    Health(Result<Health, ApiError>),
    Models(Result<Vec<Model>, ApiError>, bool),
    Chat(u64, crimson_api::ChatEvent),
    /// A reply ended; the error, if it failed.
    End(u64, Option<String>),
}

/// Runs the chat until the user quits.
pub async fn run(opts: Options) -> std::io::Result<()> {
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let r = event_loop(&mut terminal, opts).await;
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    r
}

async fn event_loop(terminal: &mut ratatui::DefaultTerminal, opts: Options) -> std::io::Result<()> {
    let client = opts.client;
    let mut app = App::new(client.base().to_string(), opts.model);
    for w in opts.warnings {
        app.error(w);
    }
    app.notice(format!("Saarlet node {} (from {}).", client.base(), opts.source));

    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    spawn_startup(&client, &tx);

    let mut events = EventStream::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    let mut tick = 0usize;
    // The running reply: its id and task. Aborting the task drops the stream, which closes the
    // connection, which stops the node generating.
    let mut running: Option<(u64, tokio::task::JoinHandle<()>)> = None;
    let mut next_id = 0u64;

    loop {
        terminal.draw(|f| view::draw(f, &mut app, tick))?;
        let action = tokio::select! {
            ev = events.next() => match ev {
                Some(Ok(Event::Key(k))) => app.on_key(k),
                Some(Ok(Event::Paste(s))) => { app.on_paste(&s); Action::None }
                Some(Ok(_)) => Action::None,
                Some(Err(e)) => return Err(e),
                None => Action::Quit,
            },
            Some(msg) = rx.recv() => {
                match msg {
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
                    Msg::Models(Ok(m), announce) => app.set_models(m, announce),
                    Msg::Models(Err(e), _) => app.error(e.to_string()),
                    Msg::Chat(id, ev) if running.as_ref().is_some_and(|r| r.0 == id) => app.on_chat(ev),
                    Msg::End(id, err) if running.as_ref().is_some_and(|r| r.0 == id) => {
                        running = None;
                        app.on_end(err, false);
                    }
                    _ => {}
                }
                Action::None
            }
            _ = ticker.tick() => {
                tick += 1;
                Action::None
            }
        };
        match action {
            Action::None => {}
            Action::Quit => {
                if let Some((_, t)) = running.take() {
                    t.abort();
                }
                return Ok(());
            }
            Action::Stop => {
                if let Some((_, t)) = running.take() {
                    t.abort();
                }
                app.on_end(None, true);
            }
            Action::RefreshModels => {
                let (c, tx) = (client.clone(), tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(Msg::Health(c.health().await));
                    let _ = tx.send(Msg::Models(c.models().await, true));
                });
            }
            Action::Send(messages) => {
                next_id += 1;
                let id = next_id;
                let req = ChatRequest { model: app.model.clone().unwrap_or_default(), messages, ..Default::default() };
                let (c, tx) = (client.clone(), tx.clone());
                let task = tokio::spawn(async move {
                    let err = match c.chat(&req).await {
                        Ok(mut s) => loop {
                            match s.next().await {
                                Some(Ok(ev)) => {
                                    let _ = tx.send(Msg::Chat(id, ev));
                                }
                                Some(Err(e)) => break Some(e.to_string()),
                                None => break None,
                            }
                        },
                        Err(e) => Some(e.to_string()),
                    };
                    let _ = tx.send(Msg::End(id, err));
                });
                running = Some((id, task));
            }
        }
    }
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

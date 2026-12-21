//! `crimson`: a terminal coding assistant for models served by Saarlet.

use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use crimson_api::discovery::{self, Places};
use crimson_api::{ChatEvent, ChatRequest, Client, Message, Piece, Role, ThinkSplitter};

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
    /// Ask once and print the answer, without the interface. "-" or no text with input piped in
    /// reads the prompt from standard input.
    #[arg(long, short)]
    prompt: Option<String>,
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
    let (node, warnings) = match &args.url {
        Some(u) => (discovery::given(u), Vec::new()),
        None => discovery::find_node(&places),
    };
    let model = args.model.clone().or_else(|| default_model(&places));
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

    let piped = !std::io::stdin().is_terminal();
    if args.prompt.is_some() || piped {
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
        return once(&client, model, &prompt, args.show_thinking).await;
    }

    crimson_tui::run(crimson_tui::Options { client, source: node.source.to_string(), model, warnings })
        .await
        .map_err(|e| format!("terminal: {e}"))?;
    Ok(ExitCode::SUCCESS)
}

/// `[chat] model` in `~/.crimson/config.toml`.
fn default_model(places: &Places) -> Option<String> {
    let path = places.crimson_dir()?.join("config.toml");
    let t: toml::Table = std::fs::read_to_string(path).ok()?.parse().ok()?;
    t.get("chat")?.get("model")?.as_str().map(str::to_string)
}

/// One prompt, answer to standard output.
async fn once(client: &Client, model: Option<String>, prompt: &str, show_thinking: bool) -> Result<ExitCode, String> {
    let model = match model {
        Some(m) => m,
        None => {
            let models = client.models().await.map_err(|e| e.to_string())?;
            match models.as_slice() {
                [only] => only.id.clone(),
                [] => return Err("the node serves no models".into()),
                many => {
                    let ids: Vec<&str> = many.iter().map(|m| m.id.as_str()).collect();
                    return Err(format!("the node serves several models; pick one with --model: {}", ids.join(", ")));
                }
            }
        }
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
            ChatEvent::Usage(_) => {}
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

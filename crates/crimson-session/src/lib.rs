//! Projects and sessions.
//!
//! ```text
//! <project root>/.crimson/project.toml        id, created, last seen path
//! ~/.crimson/sessions/<project-id>/<session-id>/
//!   meta.json          title, project path, model, start and update times, state
//!   events.jsonl       append-only: prompts, messages, tool results, changes, undos
//!   snapshots/<turn>/  each file as it was before Crimson's first change to it in that turn
//!   output/            full command output that the model saw shortened
//! ```
//!
//! Events are only appended, one JSON object per line, flushed as written: a crash loses at most
//! the line being written.

pub mod project;
pub mod time;

use std::fs::{File, OpenOptions};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use crimson_api::Message;
use serde::{Deserialize, Serialize};

pub use project::Project;

/// One line of `events.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Start {
        time: String,
        project_path: String,
        version: String,
        model: String,
        mode: String,
    },
    /// The user's prompt to an agent.
    User {
        agent: String,
        text: String,
        time: String,
    },
    /// A message of an agent's conversation: the assistant's (with its tool calls) or a tool result.
    Message {
        agent: String,
        message: Message,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<String>,
    },
    /// A file Crimson changed in a turn.
    Change {
        agent: String,
        turn: u64,
        path: String,
        added: usize,
        removed: usize,
    },
    /// `/undo`: the turn's files were restored.
    Undo {
        turn: u64,
        files: Vec<String>,
    },
    /// An agent's earlier messages were replaced by a summary: replay keeps the system message, the
    /// summary, and the last `kept` messages before this point.
    Compacted {
        agent: String,
        summary: String,
        kept: usize,
    },
    Mode {
        mode: String,
    },
    Model {
        model: String,
    },
    /// An agent that does not edit asked for a change (`request_edit`): it goes on the edit queue.
    EditRequested {
        id: u32,
        by: String,
        path: String,
        what: String,
        why: String,
    },
    /// An edit request was done or declined (`resolve_edit`).
    EditResolved {
        id: u32,
        by: String,
        done: bool,
        note: String,
    },
    End {
        time: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    pub project_id: String,
    pub project_path: String,
    pub title: String,
    pub model: String,
    pub started: String,
    pub updated: String,
    /// `active` or `ended`.
    pub state: String,
}

/// `~/.crimson`.
#[derive(Debug, Clone)]
pub struct Home {
    pub dir: PathBuf,
}

impl Home {
    pub fn new(dir: PathBuf) -> Self {
        Home { dir }
    }

    pub fn sessions_dir(&self, project_id: &str) -> PathBuf {
        self.dir.join("sessions").join(project_id)
    }

    /// `~/.crimson/projects/<id>/`: the project's own data (memory, trust).
    pub fn project_dir(&self, project_id: &str) -> PathBuf {
        self.dir.join("projects").join(project_id)
    }
}

pub struct Session {
    pub id: String,
    pub dir: PathBuf,
    pub meta: Meta,
    events: File,
    /// The current turn (one user prompt and everything done for it).
    turn: u64,
    /// Files snapshotted in the current turn.
    snapped: Vec<String>,
}

impl Session {
    /// Starts a new session for `project`.
    pub fn create(home: &Home, project: &Project, model: &str) -> std::io::Result<Session> {
        let now = time::now();
        let id = format!("{}-{}", time::compact(&now), &uuid::Uuid::new_v4().simple().to_string()[..6]);
        let dir = home.sessions_dir(&project.id).join(&id);
        std::fs::create_dir_all(&dir)?;
        let meta = Meta {
            id: id.clone(),
            project_id: project.id.clone(),
            project_path: project.root.display().to_string(),
            title: String::new(),
            model: model.to_string(),
            started: now.clone(),
            updated: now,
            state: "active".into(),
        };
        let events = OpenOptions::new().create(true).append(true).open(dir.join("events.jsonl"))?;
        let s = Session { id, dir, meta, events, turn: 0, snapped: Vec::new() };
        s.write_meta()?;
        Ok(s)
    }

    /// Opens an existing session to continue it (events are appended to the same log).
    pub fn open(dir: &Path) -> std::io::Result<(Session, Vec<Event>)> {
        let meta: Meta = serde_json::from_str(&std::fs::read_to_string(dir.join("meta.json"))?)
            .map_err(|e| std::io::Error::other(format!("{}: {e}", dir.join("meta.json").display())))?;
        let events = read_events(&dir.join("events.jsonl"))?;
        let turn = events
            .iter()
            .filter_map(|e| match e {
                Event::Change { turn, .. } | Event::Undo { turn, .. } => Some(*turn),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .max(highest_snapshot(dir));
        let file = OpenOptions::new().create(true).append(true).open(dir.join("events.jsonl"))?;
        let mut s =
            Session { id: meta.id.clone(), dir: dir.to_path_buf(), meta, events: file, turn, snapped: Vec::new() };
        s.meta.state = "active".into();
        s.write_meta()?;
        Ok((s, events))
    }

    fn write_meta(&self) -> std::io::Result<()> {
        let tmp = self.dir.join("meta.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.meta).unwrap_or_default())?;
        std::fs::rename(tmp, self.dir.join("meta.json"))
    }

    /// Appends an event; also keeps `meta.json` current (title from the first prompt, times).
    pub fn append(&mut self, ev: &Event) -> std::io::Result<()> {
        let mut line = serde_json::to_string(ev).map_err(std::io::Error::other)?;
        line.push('\n');
        self.events.write_all(line.as_bytes())?;
        self.events.flush()?;
        let mut meta_changed = false;
        match ev {
            Event::User { text, .. } if self.meta.title.is_empty() => {
                self.meta.title = title_of(text);
                meta_changed = true;
            }
            Event::Model { model } => {
                self.meta.model = model.clone();
                meta_changed = true;
            }
            Event::End { .. } => {
                self.meta.state = "ended".into();
                meta_changed = true;
            }
            _ => {}
        }
        let now = time::now();
        if meta_changed || self.meta.updated.get(..16) != now.get(..16) {
            self.meta.updated = now;
            self.write_meta()?;
        }
        Ok(())
    }

    /// Starts a turn: changes from now on are undone together.
    pub fn begin_turn(&mut self) -> u64 {
        self.turn += 1;
        self.snapped.clear();
        self.turn
    }

    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// Where full command output goes.
    pub fn output_dir(&self) -> PathBuf {
        self.dir.join("output")
    }

    /// Keeps `before` (`None`: the file did not exist) as the turn's snapshot of `rel`, the first
    /// time the file changes in this turn.
    pub fn snapshot(&mut self, rel: &str, abs: &Path, before: Option<&str>) -> std::io::Result<()> {
        if self.snapped.iter().any(|r| r == rel) {
            return Ok(());
        }
        let dir = self.dir.join("snapshots").join(self.turn.to_string());
        std::fs::create_dir_all(&dir)?;
        let n = self.snapped.len();
        if let Some(b) = before {
            std::fs::write(dir.join(n.to_string()), b)?;
        }
        let entry =
            SnapEntry { rel: rel.to_string(), abs: abs.display().to_string(), existed: before.is_some(), file: n };
        let mut f = OpenOptions::new().create(true).append(true).open(dir.join("manifest.jsonl"))?;
        writeln!(f, "{}", serde_json::to_string(&entry).map_err(std::io::Error::other)?)?;
        self.snapped.push(rel.to_string());
        Ok(())
    }

    /// Restores the files of the latest turn not yet undone. Returns the turn and the files.
    pub fn undo(&mut self) -> Result<(u64, Vec<String>), String> {
        let undone: Vec<u64> = read_events(&self.dir.join("events.jsonl"))
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|e| if let Event::Undo { turn, .. } = e { Some(turn) } else { None })
            .collect();
        let snaps = self.dir.join("snapshots");
        let mut turns: Vec<u64> = std::fs::read_dir(&snaps)
            .map(|rd| rd.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
            .unwrap_or_default();
        turns.sort_unstable();
        let Some(&turn) = turns.iter().rev().find(|t| !undone.contains(t)) else {
            return Err("nothing to undo".into());
        };
        let dir = snaps.join(turn.to_string());
        let manifest = std::fs::read_to_string(dir.join("manifest.jsonl")).map_err(|e| e.to_string())?;
        let mut files = Vec::new();
        for line in manifest.lines().filter(|l| !l.trim().is_empty()) {
            let e: SnapEntry = serde_json::from_str(line).map_err(|e| e.to_string())?;
            let abs = PathBuf::from(&e.abs);
            if e.existed {
                let body = std::fs::read(dir.join(e.file.to_string())).map_err(|x| format!("{}: {x}", e.rel))?;
                std::fs::write(&abs, body).map_err(|x| format!("{}: {x}", e.rel))?;
            } else if abs.exists() {
                std::fs::remove_file(&abs).map_err(|x| format!("{}: {x}", e.rel))?;
            }
            files.push(e.rel);
        }
        self.append(&Event::Undo { turn, files: files.clone() }).map_err(|e| e.to_string())?;
        // Changes after an undo start a new turn, so the next undo does not reach back across it.
        self.begin_turn();
        Ok((turn, files))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct SnapEntry {
    rel: String,
    abs: String,
    existed: bool,
    file: usize,
}

fn highest_snapshot(dir: &Path) -> u64 {
    std::fs::read_dir(dir.join("snapshots"))
        .map(|rd| rd.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).max().unwrap_or(0))
        .unwrap_or(0)
}

/// Reads an event log, skipping a damaged last line (a crash mid-write).
pub fn read_events(path: &Path) -> std::io::Result<Vec<Event>> {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for line in std::io::BufReader::new(f).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(e) = serde_json::from_str(&line) {
            out.push(e);
        }
    }
    Ok(out)
}

/// The sessions of a project, newest first.
pub fn list_sessions(home: &Home, project_id: &str) -> Vec<Meta> {
    let mut out: Vec<Meta> = std::fs::read_dir(home.sessions_dir(project_id))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path().join("meta.json")).ok())
                .filter_map(|s| serde_json::from_str(&s).ok())
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a: &Meta, b: &Meta| b.updated.cmp(&a.updated).then(b.id.cmp(&a.id)));
    out
}

/// A session's title: the first line of its first prompt, shortened.
fn title_of(prompt: &str) -> String {
    let first = prompt.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if first.chars().count() > 72 {
        format!("{}…", first.chars().take(71).collect::<String>())
    } else {
        first.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crimson_api::Role;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crimson-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn events_meta_and_listing() {
        let base = tmp("events");
        let proj_dir = base.join("proj");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let project = Project::open(&proj_dir).unwrap();
        let home = Home::new(base.join("home"));
        let mut s = Session::create(&home, &project, "m").unwrap();
        s.append(&Event::User {
            agent: "lead".into(),
            text: "Fix the failing test\nin parser.rs".into(),
            time: time::now(),
        })
        .unwrap();
        s.append(&Event::Message {
            agent: "lead".into(),
            message: Message::new(Role::Assistant, "Done."),
            thinking: None,
        })
        .unwrap();
        // A damaged last line is skipped.
        std::fs::OpenOptions::new()
            .append(true)
            .open(s.dir.join("events.jsonl"))
            .unwrap()
            .write_all(b"{\"type\":\"us")
            .unwrap();
        let (s2, events) = Session::open(&s.dir).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(s2.meta.title, "Fix the failing test");
        let list = list_sessions(&home, &project.id);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, s.id);
    }

    #[test]
    fn undo_restores_the_last_turn() {
        let base = tmp("undo");
        let proj_dir = base.join("proj");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let project = Project::open(&proj_dir).unwrap();
        let mut s = Session::create(&Home::new(base.join("home")), &project, "m").unwrap();
        let a = proj_dir.join("a.txt");
        let b = proj_dir.join("b.txt");
        std::fs::write(&a, "one").unwrap();

        s.begin_turn();
        s.snapshot("a.txt", &a, Some("one")).unwrap();
        std::fs::write(&a, "two").unwrap();
        s.snapshot("a.txt", &a, Some("two")).unwrap(); // second change in the turn: first snapshot kept
        std::fs::write(&a, "three").unwrap();

        s.begin_turn();
        s.snapshot("a.txt", &a, Some("three")).unwrap();
        std::fs::write(&a, "four").unwrap();
        s.snapshot("b.txt", &b, None).unwrap();
        std::fs::write(&b, "new").unwrap();

        assert_eq!(s.undo().unwrap(), (2, vec!["a.txt".to_string(), "b.txt".to_string()]));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "three");
        assert!(!b.exists());
        assert_eq!(s.undo().unwrap().0, 1);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "one");
        assert_eq!(s.undo().unwrap_err(), "nothing to undo");
    }
}

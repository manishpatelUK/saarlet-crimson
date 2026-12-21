//! The edit queue: changes that agents which do not edit (explorer, reviewer, researcher) asked for.
//! The lead sees the open ones, and does them, gives them to a coder, or declines them; whoever does
//! one marks it done or declined. The queue is rebuilt from the session log on resume.

use crimson_session::Event;

#[derive(Debug, Clone, PartialEq)]
pub enum EditState {
    Open,
    Done { by: String, note: String },
    Declined { by: String, reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditRequest {
    pub id: u32,
    pub by: String,
    pub path: String,
    pub what: String,
    pub why: String,
    pub state: EditState,
}

impl EditRequest {
    /// One line for the model or the user.
    pub fn line(&self) -> String {
        format!("#{} {} — {} (asked by {}: {})", self.id, self.path, self.what, self.by, self.why)
    }
}

#[derive(Debug, Clone, Default)]
pub struct EditQueue {
    pub items: Vec<EditRequest>,
}

impl EditQueue {
    pub fn from_events(events: &[Event]) -> Self {
        let mut q = EditQueue::default();
        for e in events {
            q.apply(e);
        }
        q
    }

    /// Applies a logged event (on resume, and as requests are made).
    pub fn apply(&mut self, e: &Event) {
        match e {
            Event::EditRequested { id, by, path, what, why } => self.items.push(EditRequest {
                id: *id,
                by: by.clone(),
                path: path.clone(),
                what: what.clone(),
                why: why.clone(),
                state: EditState::Open,
            }),
            Event::EditResolved { id, by, done, note } => {
                if let Some(r) = self.items.iter_mut().find(|r| r.id == *id) {
                    r.state = if *done {
                        EditState::Done { by: by.clone(), note: note.clone() }
                    } else {
                        EditState::Declined { by: by.clone(), reason: note.clone() }
                    };
                }
            }
            _ => {}
        }
    }

    pub fn next_id(&self) -> u32 {
        self.items.iter().map(|r| r.id).max().unwrap_or(0) + 1
    }

    pub fn open(&self) -> Vec<&EditRequest> {
        self.items.iter().filter(|r| r.state == EditState::Open).collect()
    }

    /// The open requests as a note for the lead, if any.
    pub fn note(&self) -> Option<String> {
        let open = self.open();
        if open.is_empty() {
            return None;
        }
        Some(format!(
            "Open edit requests from other agents:\n{}\nFor each: do it yourself, give it to a coder \
             (spawn_agent with role coder, naming the request numbers), ask the user, or decline it with \
             resolve_edit and the reason.",
            open.iter().map(|r| format!("- {}", r.line())).collect::<Vec<_>>().join("\n")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_resolutions_replay() {
        let events = vec![
            Event::EditRequested {
                id: 1,
                by: "reviewer-1".into(),
                path: "a.py".into(),
                what: "x".into(),
                why: "y".into(),
            },
            Event::EditRequested {
                id: 2,
                by: "explorer-2".into(),
                path: "b.py".into(),
                what: "x".into(),
                why: "y".into(),
            },
            Event::EditResolved { id: 1, by: "coder-3".into(), done: true, note: "fixed".into() },
        ];
        let q = EditQueue::from_events(&events);
        assert_eq!(q.open().iter().map(|r| r.id).collect::<Vec<_>>(), [2]);
        assert_eq!(q.next_id(), 3);
        assert!(q.note().unwrap().contains("#2 b.py"));
    }
}

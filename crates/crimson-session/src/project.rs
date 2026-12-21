//! The project: its root folder and its id.
//!
//! The root is the top of the git repository Crimson starts in, or the start folder. The id lives in
//! `<root>/.crimson/project.toml`, so renaming or moving the folder keeps its sessions; `.crimson/` is
//! added to `.git/info/exclude` (not `.gitignore`) so nothing appears in the user's commits.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectFile {
    id: String,
    created: String,
    /// Where the project was last seen: a different path that still exists means a copy.
    path: String,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub id: String,
    /// The id was made just now.
    pub new: bool,
    /// The recorded path differs from the root and still holds a project with the same id: this
    /// folder may be a copy. The caller asks, then calls [`Project::make_copy`] or
    /// [`Project::confirm_moved`].
    pub maybe_copy_of: Option<PathBuf>,
}

impl Project {
    /// Finds the root from `start` and reads or creates the project file.
    pub fn open(start: &Path) -> std::io::Result<Project> {
        let start = dunce::canonicalize(start)?;
        let root = start.ancestors().find(|a| a.join(".git").exists()).unwrap_or(&start).to_path_buf();
        let file = root.join(".crimson").join("project.toml");
        let here = root.display().to_string();
        let existing: Option<ProjectFile> = std::fs::read_to_string(&file).ok().and_then(|s| toml::from_str(&s).ok());
        let (pf, new) = match existing {
            Some(pf) => (pf, false),
            None => {
                let pf = ProjectFile {
                    id: uuid::Uuid::new_v4().to_string(),
                    created: crate::time::now(),
                    path: here.clone(),
                };
                write(&file, &pf)?;
                exclude_from_git(&root);
                (pf, true)
            }
        };
        let mut maybe_copy_of = None;
        if pf.path != here {
            let other = PathBuf::from(&pf.path);
            let same_id_there = std::fs::read_to_string(other.join(".crimson").join("project.toml"))
                .ok()
                .and_then(|s| toml::from_str::<ProjectFile>(&s).ok())
                .is_some_and(|o| o.id == pf.id);
            if same_id_there {
                maybe_copy_of = Some(other);
            } else {
                // Moved or renamed: just record the new place.
                write(&file, &ProjectFile { path: here, ..pf.clone() })?;
            }
        }
        Ok(Project { root, id: pf.id, new, maybe_copy_of })
    }

    /// This folder is a copy: give it its own id (its sessions start empty).
    pub fn make_copy(&mut self) -> std::io::Result<()> {
        let pf = ProjectFile {
            id: uuid::Uuid::new_v4().to_string(),
            created: crate::time::now(),
            path: self.root.display().to_string(),
        };
        write(&self.root.join(".crimson").join("project.toml"), &pf)?;
        self.id = pf.id;
        self.new = true;
        self.maybe_copy_of = None;
        Ok(())
    }

    /// This folder is the project (the other one is the copy, or will be deleted): record it here.
    pub fn confirm_moved(&mut self) -> std::io::Result<()> {
        let file = self.root.join(".crimson").join("project.toml");
        let mut pf: ProjectFile = toml::from_str(&std::fs::read_to_string(&file)?).map_err(std::io::Error::other)?;
        pf.path = self.root.display().to_string();
        write(&file, &pf)?;
        self.maybe_copy_of = None;
        Ok(())
    }

    /// `<root>/.crimson/`.
    pub fn local_dir(&self) -> PathBuf {
        self.root.join(".crimson")
    }
}

fn write(file: &Path, pf: &ProjectFile) -> std::io::Result<()> {
    std::fs::create_dir_all(file.parent().expect("parent"))?;
    let body = format!(
        "# Crimson's id for this project: its sessions and memory are filed under it.\n{}",
        toml::to_string(pf).map_err(std::io::Error::other)?
    );
    std::fs::write(file, body)
}

/// Adds `.crimson/` to `.git/info/exclude`, once.
fn exclude_from_git(root: &Path) {
    let git = root.join(".git");
    if !git.is_dir() {
        return; // a worktree's .git is a file; nothing to do there
    }
    let ex = git.join("info").join("exclude");
    let cur = std::fs::read_to_string(&ex).unwrap_or_default();
    if cur.lines().any(|l| l.trim() == ".crimson/" || l.trim() == ".crimson") {
        return;
    }
    let _ = std::fs::create_dir_all(git.join("info"));
    let sep = if cur.is_empty() || cur.ends_with('\n') { "" } else { "\n" };
    let _ = std::fs::write(&ex, format!("{cur}{sep}# Crimson's project id and settings\n.crimson/\n"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crimson-project-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        dunce::canonicalize(&d).unwrap()
    }

    #[test]
    fn root_id_and_git_exclude() {
        let d = tmp("root");
        std::fs::create_dir_all(d.join(".git/info")).unwrap();
        std::fs::create_dir_all(d.join("src/deep")).unwrap();
        let p = Project::open(&d.join("src/deep")).unwrap();
        assert_eq!(p.root, d);
        assert!(p.new);
        let again = Project::open(&d).unwrap();
        assert_eq!(again.id, p.id);
        assert!(!again.new);
        let ex = std::fs::read_to_string(d.join(".git/info/exclude")).unwrap();
        assert_eq!(ex.matches(".crimson/").count(), 1);
    }

    #[test]
    fn moved_and_copied() {
        let base = tmp("copy");
        let a = base.join("a");
        std::fs::create_dir_all(&a).unwrap();
        let p = Project::open(&a).unwrap();

        // Copied: both folders hold the id.
        let b = base.join("b");
        std::fs::create_dir_all(b.join(".crimson")).unwrap();
        std::fs::copy(a.join(".crimson/project.toml"), b.join(".crimson/project.toml")).unwrap();
        let mut copy = Project::open(&b).unwrap();
        assert_eq!(copy.maybe_copy_of.as_deref(), Some(a.as_path()));
        copy.make_copy().unwrap();
        assert_ne!(copy.id, p.id);
        assert!(Project::open(&b).unwrap().maybe_copy_of.is_none());

        // Moved: the old folder is gone.
        let c = base.join("c");
        std::fs::rename(&a, &c).unwrap();
        let moved = Project::open(&c).unwrap();
        assert_eq!(moved.id, p.id);
        assert!(moved.maybe_copy_of.is_none());
    }
}

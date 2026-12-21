//! The project's permissions file, and whether to trust it.
//!
//! `.crimson/permissions.toml` lets commands run without asking. A file that came with the project
//! (a clone, an archive, someone else's edit) must not do that unseen, so its allow list is used
//! only when it matches the copy this user last trusted, kept outside the project in
//! `~/.crimson/projects/<project id>/permissions-trusted.toml`. Crimson updates that copy when it
//! writes the file itself ("always" in an approval). Deny lists only take permissions away, so they
//! always apply.

use std::path::{Path, PathBuf};

use crimson_tools::permissions::PermissionsFile;

#[derive(Debug, Clone)]
pub struct PermissionsPaths {
    /// `<project>/.crimson/permissions.toml`.
    pub file: PathBuf,
    /// The trusted copy.
    pub trusted: PathBuf,
}

impl PermissionsPaths {
    pub fn new(project_local_dir: &Path, home_project_dir: &Path) -> Self {
        PermissionsPaths {
            file: project_local_dir.join("permissions.toml"),
            trusted: home_project_dir.join("permissions-trusted.toml"),
        }
    }

    /// The lists to use, and a warning when the allow list was left out or the file is broken.
    pub fn load(&self) -> (PermissionsFile, Option<String>) {
        let mut f = match PermissionsFile::load(&self.file) {
            Ok(f) => f,
            Err(e) => return (PermissionsFile::default(), Some(format!("ignored the permissions file: {e}"))),
        };
        if f.commands.allow.is_empty() || self.is_trusted() {
            return (f, None);
        }
        let n = f.commands.allow.len();
        f.commands.allow.clear();
        let warning = format!(
            "{} allows {n} command prefix{} to run without asking, but you have not approved this version of it. \
             Read it, then type /trust to use it (until then Crimson asks).",
            self.file.display(),
            if n == 1 { "" } else { "es" }
        );
        (f, Some(warning))
    }

    pub fn is_trusted(&self) -> bool {
        match (std::fs::read(&self.file), std::fs::read(&self.trusted)) {
            (Ok(a), Ok(b)) => a == b,
            (Err(_), _) => true,
            _ => false,
        }
    }

    /// Records the file as it is now as trusted.
    pub fn trust(&self) -> std::io::Result<()> {
        if let Some(d) = self.trusted.parent() {
            std::fs::create_dir_all(d)?;
        }
        match std::fs::read(&self.file) {
            Ok(b) => std::fs::write(&self.trusted, b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Adds an allow prefix, keeping the file trusted only if it was before (a file nobody approved
    /// stays unapproved: Crimson adding one line must not approve the rest).
    pub fn allow(&self, prefix: &str) -> std::io::Result<()> {
        let was_trusted = self.is_trusted();
        let mut f = PermissionsFile::load(&self.file).map_err(std::io::Error::other)?;
        if !f.commands.allow.iter().any(|a| a == prefix) {
            f.commands.allow.push(prefix.to_string());
        }
        f.save(&self.file)?;
        if was_trusted { self.trust() } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unapproved_allow_list_is_left_out() {
        let d = std::env::temp_dir().join(format!("crimson-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = PermissionsPaths::new(&d.join("proj/.crimson"), &d.join("home/projects/x"));
        // No file: nothing to trust, nothing to warn about.
        assert!(p.load().1.is_none());

        // Crimson writes it ("always"): trusted.
        p.allow("cargo test").unwrap();
        let (f, w) = p.load();
        assert_eq!(f.commands.allow, ["cargo test"]);
        assert!(w.is_none());

        // Someone else changes it: the allow list is ignored until /trust; deny still applies.
        std::fs::write(&p.file, "[commands]\nallow = [\"rm\"]\ndeny = [\"make deploy\"]\n").unwrap();
        let (f, w) = p.load();
        assert!(f.commands.allow.is_empty());
        assert_eq!(f.commands.deny, ["make deploy"]);
        assert!(w.unwrap().contains("/trust"));
        // Adding a line does not approve it.
        p.allow("ls").unwrap();
        assert!(!p.is_trusted());
        p.trust().unwrap();
        assert_eq!(p.load().0.commands.allow, ["rm", "ls"]);
    }
}

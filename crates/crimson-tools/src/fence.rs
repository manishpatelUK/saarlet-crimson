//! The project fence: every path a tool touches must resolve inside the project root (or a folder
//! the user added). Symbolic links are followed before checking, so a link cannot lead outside.

use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Fence {
    root: PathBuf,
    extra: Vec<PathBuf>,
}

impl Fence {
    /// A fence around `root`, which must exist.
    pub fn new(root: &Path) -> std::io::Result<Self> {
        Ok(Fence { root: dunce::canonicalize(root)?, extra: Vec::new() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Lets tools also use `dir` (added by the user).
    pub fn allow(&mut self, dir: &Path) -> std::io::Result<()> {
        self.extra.push(dunce::canonicalize(dir)?);
        Ok(())
    }

    /// Resolves `path` (relative to the root, or absolute) to an absolute path inside the fence.
    /// The path need not exist; its nearest existing ancestor is resolved through links.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let path = path.trim();
        if path.is_empty() {
            return Err("the path is empty".into());
        }
        let p = Path::new(path);
        let joined = if p.is_absolute() { p.to_path_buf() } else { self.root.join(p) };
        let normal = normalise(&joined);
        // Resolve the longest existing prefix through symbolic links, then add the rest.
        let mut existing = normal.clone();
        let mut rest = Vec::new();
        while !existing.exists() {
            match (existing.file_name().map(|n| n.to_os_string()), existing.parent()) {
                (Some(n), Some(parent)) => {
                    rest.push(n);
                    existing = parent.to_path_buf();
                }
                _ => break,
            }
        }
        let mut real = dunce::canonicalize(&existing).map_err(|e| format!("{path}: {e}"))?;
        for n in rest.into_iter().rev() {
            real.push(n);
        }
        if self.inside(&real) {
            Ok(real)
        } else {
            Err(format!(
                "{path} is outside the project folder ({}); tools may only use files inside it",
                self.root.display()
            ))
        }
    }

    fn inside(&self, p: &Path) -> bool {
        p.starts_with(&self.root) || self.extra.iter().any(|d| p.starts_with(d))
    }

    /// `p` relative to the root, with `/` separators (for messages and the transcript).
    pub fn relative(&self, p: &Path) -> String {
        let r = p.strip_prefix(&self.root).unwrap_or(p);
        let s = r.to_string_lossy().replace('\\', "/");
        if s.is_empty() { ".".into() } else { s }
    }
}

/// Removes `.` and resolves `..` lexically.
fn normalise(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crimson-fence-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        d
    }

    #[test]
    fn inside_and_outside() {
        let root = tmp("io");
        let f = Fence::new(&root).unwrap();
        let r = f.resolve("src/new/file.rs").unwrap();
        assert!(r.ends_with("src/new/file.rs"));
        assert_eq!(f.relative(&r), "src/new/file.rs");
        assert!(f.resolve("./src/../src/a.rs").is_ok());
        assert!(f.resolve("../outside.txt").unwrap_err().contains("outside the project folder"));
        assert!(f.resolve("src/../../x").is_err());
        let abs = f.root().join("src/a.rs");
        assert!(f.resolve(abs.to_str().unwrap()).is_ok());
        let other = std::env::temp_dir().join("crimson-elsewhere.txt");
        assert!(f.resolve(other.to_str().unwrap()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_cannot_lead_out() {
        let root = tmp("link");
        let outside = tmp("link-target");
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
        let f = Fence::new(&root).unwrap();
        assert!(f.resolve("escape/secret.txt").is_err());
        let mut f2 = f.clone();
        f2.allow(&outside).unwrap();
        assert!(f2.resolve("escape/secret.txt").is_ok());
    }
}

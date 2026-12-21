//! Finding the Saarlet node: the first of
//!
//! 1. `SAARLET_URL` in the environment;
//! 2. `[saarlet] url` in `~/.crimson/config.toml`;
//! 3. `[server] host` and `port` of a node configured on this machine (`~/.saarlet/saarlet.toml`);
//! 4. `http://127.0.0.1:8080`.
//!
//! Everything read from the machine comes in through [`Places`], so tests never touch the real
//! home folder or environment.

use std::path::PathBuf;

/// The default Saarlet API address.
pub const DEFAULT_URL: &str = "http://127.0.0.1:8080";

/// Where discovery looks.
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// The user's home folder.
    pub home: Option<PathBuf>,
    /// The value of `SAARLET_URL`, if set.
    pub saarlet_url: Option<String>,
}

impl Places {
    /// This machine's home folder and environment.
    pub fn from_env() -> Self {
        Places { home: home_dir(), saarlet_url: std::env::var("SAARLET_URL").ok().filter(|v| !v.trim().is_empty()) }
    }

    /// `~/.crimson`, Crimson's own folder.
    pub fn crimson_dir(&self) -> Option<PathBuf> {
        self.home.as_ref().map(|h| h.join(".crimson"))
    }
}

/// Where the node's address came from, so Crimson can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeSource {
    /// Given on the command line.
    Argument,
    Environment,
    CrimsonConfig(PathBuf),
    SaarletConfig(PathBuf),
    Default,
}

impl std::fmt::Display for NodeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NodeSource::Argument => write!(f, "--url"),
            NodeSource::Environment => write!(f, "SAARLET_URL"),
            NodeSource::CrimsonConfig(p) | NodeSource::SaarletConfig(p) => write!(f, "{}", p.display()),
            NodeSource::Default => write!(f, "the default address"),
        }
    }
}

/// A Saarlet node's API address (no trailing slash, no `/v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub url: String,
    pub source: NodeSource,
}

/// Finds the node. A problem with a config file (unreadable, not TOML) is returned as a warning and
/// discovery goes on to the next place.
pub fn find_node(places: &Places) -> (Node, Vec<String>) {
    let mut warnings = Vec::new();
    if let Some(url) = &places.saarlet_url {
        return (node(url, NodeSource::Environment), warnings);
    }
    if let Some(home) = &places.home {
        let crimson = home.join(".crimson").join("config.toml");
        match read_toml(&crimson) {
            Ok(Some(t)) => {
                if let Some(url) = t.get("saarlet").and_then(|s| s.get("url")).and_then(|u| u.as_str()) {
                    return (node(url, NodeSource::CrimsonConfig(crimson)), warnings);
                }
            }
            Ok(None) => {}
            Err(e) => warnings.push(e),
        }
        let saarlet = home.join(".saarlet").join("saarlet.toml");
        match read_toml(&saarlet) {
            Ok(Some(t)) => {
                if let Some(url) = from_saarlet_config(&t) {
                    return (node(&url, NodeSource::SaarletConfig(saarlet)), warnings);
                }
            }
            Ok(None) => {}
            Err(e) => warnings.push(e),
        }
    }
    (node(DEFAULT_URL, NodeSource::Default), warnings)
}

/// A node given explicitly (`--url`).
pub fn given(url: &str) -> Node {
    node(url, NodeSource::Argument)
}

fn node(url: &str, source: NodeSource) -> Node {
    Node { url: normalise(url), source }
}

/// Adds `http://` when no scheme is given; drops a trailing `/` and `/v1`.
pub fn normalise(url: &str) -> String {
    let mut u = url.trim().to_string();
    if !u.contains("://") {
        u = format!("http://{u}");
    }
    while u.ends_with('/') {
        u.pop();
    }
    if let Some(s) = u.strip_suffix("/v1") {
        u = s.to_string();
    }
    u
}

/// The address a node configured on this machine listens on, as a client reaches it: a wildcard
/// host (`0.0.0.0`, `::`) becomes loopback.
fn from_saarlet_config(t: &toml::Table) -> Option<String> {
    let server = t.get("server")?.as_table()?;
    let port = server.get("port").and_then(|p| p.as_integer()).unwrap_or(8080);
    let host = server.get("host").and_then(|h| h.as_str()).unwrap_or("127.0.0.1");
    let host = match host.trim() {
        "" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1".to_string(),
        h if h.contains(':') && !h.starts_with('[') => format!("[{h}]"),
        h => h.to_string(),
    };
    Some(format!("http://{host}:{port}"))
}

fn read_toml(path: &std::path::Path) -> Result<Option<toml::Table>, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => s
            .parse::<toml::Table>()
            .map(Some)
            .map_err(|e| format!("{} is not valid TOML, so it was skipped: {}", path.display(), e.message())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} could not be read, so it was skipped: {e}", path.display())),
    }
}

fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crimson-discovery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(home: &std::path::Path, rel: &str, body: &str) {
        let p = home.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn environment_wins() {
        let home = temp_home("env");
        write(&home, ".crimson/config.toml", "[saarlet]\nurl = \"http://a:1\"\n");
        let (n, w) = find_node(&Places { home: Some(home), saarlet_url: Some("b:2/v1/".into()) });
        assert_eq!(n, Node { url: "http://b:2".into(), source: NodeSource::Environment });
        assert!(w.is_empty());
    }

    #[test]
    fn crimson_config_then_saarlet_config_then_default() {
        let home = temp_home("order");
        write(&home, ".saarlet/saarlet.toml", "[server]\nport = 18800\nhost = \"0.0.0.0\"\n");
        let places = Places { home: Some(home.clone()), saarlet_url: None };
        let (n, _) = find_node(&places);
        assert_eq!(n.url, "http://127.0.0.1:18800");
        assert!(matches!(n.source, NodeSource::SaarletConfig(_)));

        write(&home, ".crimson/config.toml", "[saarlet]\nurl = \"https://gpu-box:8443\"\n");
        let (n, _) = find_node(&places);
        assert_eq!(n.url, "https://gpu-box:8443");
        assert!(matches!(n.source, NodeSource::CrimsonConfig(_)));

        let (n, _) = find_node(&Places { home: Some(temp_home("empty")), saarlet_url: None });
        assert_eq!(n, Node { url: DEFAULT_URL.into(), source: NodeSource::Default });
    }

    #[test]
    fn saarlet_config_hosts() {
        let t = |s: &str| from_saarlet_config(&s.parse::<toml::Table>().unwrap());
        assert_eq!(t("[server]\n"), Some("http://127.0.0.1:8080".into()));
        assert_eq!(t("[server]\nhost = \"::\"\n"), Some("http://127.0.0.1:8080".into()));
        assert_eq!(t("[server]\nhost = \"10.0.0.5\"\nport = 9000\n"), Some("http://10.0.0.5:9000".into()));
        assert_eq!(t("[server]\nhost = \"fd00::1\"\n"), Some("http://[fd00::1]:8080".into()));
        assert_eq!(t("[node]\nname = \"x\"\n"), None);
    }

    #[test]
    fn a_broken_config_is_a_warning() {
        let home = temp_home("broken");
        write(&home, ".crimson/config.toml", "this is = = not toml");
        let (n, w) = find_node(&Places { home: Some(home), saarlet_url: None });
        assert_eq!(n.source, NodeSource::Default);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("not valid TOML"), "{w:?}");
    }
}

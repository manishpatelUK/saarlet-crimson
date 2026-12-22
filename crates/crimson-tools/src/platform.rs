//! The operating system, shell and project Crimson runs in, detected once at start and given to
//! every agent, so a model on Linux is never offered PowerShell and the reverse.

use std::path::{Path, PathBuf};

/// How commands are run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shell {
    /// Short name: `bash`, `zsh`, `sh`, `pwsh`, `powershell`, `cmd`.
    pub name: String,
    pub program: PathBuf,
    /// Arguments before the command text.
    pub args: Vec<String>,
}

impl Shell {
    pub fn is_powershell(&self) -> bool {
        self.name == "pwsh" || self.name == "powershell"
    }
}

#[derive(Debug, Clone)]
pub struct Platform {
    /// `macos`, `linux`, `windows`, …
    pub os: String,
    /// A readable version, e.g. "macOS 26.1" or "Ubuntu 24.04.1 LTS"; empty when unknown.
    pub os_version: String,
    pub arch: String,
    pub shell: Shell,
}

impl Platform {
    pub fn detect() -> Self {
        let os = std::env::consts::OS.to_string();
        Platform { os_version: os_version(&os), arch: std::env::consts::ARCH.to_string(), shell: detect_shell(), os }
    }

    /// The lines agents get about where they run.
    pub fn describe(&self) -> String {
        let os = if self.os_version.is_empty() { self.os.clone() } else { self.os_version.clone() };
        let shell_note = match self.shell.name.as_str() {
            "pwsh" | "powershell" => "PowerShell syntax; paths use \\ (/ also works)",
            "cmd" => "cmd.exe syntax; paths use \\",
            _ => "POSIX shell syntax; paths use /",
        };
        format!(
            "Operating system: {os} ({arch}).\nShell: {name}; run_command runs `{prog} {args} <command>`, so write {shell_note}.",
            arch = self.arch,
            name = self.shell.name,
            prog = self.shell.program.display(),
            args = self.shell.args.join(" "),
        )
    }
}

fn os_version(os: &str) -> String {
    let out = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    match os {
        "macos" => {
            let v = out("sw_vers", &["-productVersion"]);
            if v.is_empty() { String::new() } else { format!("macOS {v}") }
        }
        "linux" => std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| {
                s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string()))
            })
            .unwrap_or_else(|| "Linux".into()),
        "windows" => {
            let v = out("cmd", &["/C", "ver"]);
            if v.is_empty() { "Windows".into() } else { v }
        }
        _ => String::new(),
    }
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or(".EXE;.CMD;.BAT".into()).split(';').map(|e| e.to_lowercase()).collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for e in &exts {
            let p = dir.join(format!("{name}{e}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn detect_shell() -> Shell {
    if cfg!(windows) {
        for name in ["pwsh", "powershell"] {
            if let Some(p) = which(name) {
                return Shell {
                    name: name.into(),
                    program: p,
                    args: vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into()],
                };
            }
        }
        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
        return Shell {
            name: "cmd".into(),
            program: comspec.into(),
            args: vec!["/D".into(), "/S".into(), "/C".into()],
        };
    }
    // Models write bash; the user's shell is used when it is bash or zsh, which accept it.
    if let Ok(s) = std::env::var("SHELL") {
        let p = PathBuf::from(&s);
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if (name == "bash" || name == "zsh") && p.is_file() {
            return Shell { name, program: p, args: vec!["-c".into()] };
        }
    }
    for (name, path) in [("bash", "/bin/bash"), ("bash", "/usr/bin/bash")] {
        if Path::new(path).is_file() {
            return Shell { name: name.into(), program: path.into(), args: vec!["-c".into()] };
        }
    }
    Shell { name: "sh".into(), program: "/bin/sh".into(), args: vec!["-c".into()] }
}

/// What the project is built with, from the files at its root.
/// Python's command name here: `python` on Windows (where `python3` is usually missing), else `python3`.
pub const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

/// `text` with its `python3 -m` commands spelled for this system.
pub fn local_python(text: &str) -> String {
    if PYTHON == "python3" { text.to_string() } else { text.replace("python3 -m", &format!("{PYTHON} -m")) }
}

pub fn project_facts(root: &Path) -> String {
    const KNOWN: &[(&str, &str)] = &[
        ("Cargo.toml", "Rust (cargo)"),
        ("package.json", "JavaScript/TypeScript (package.json)"),
        ("tsconfig.json", "TypeScript"),
        ("pyproject.toml", "Python (pyproject.toml)"),
        ("setup.py", "Python (setup.py)"),
        ("requirements.txt", "Python (requirements.txt)"),
        ("go.mod", "Go (go modules)"),
        ("pom.xml", "Java (Maven)"),
        ("build.gradle", "Java/Kotlin (Gradle)"),
        ("build.gradle.kts", "Kotlin/Java (Gradle)"),
        ("CMakeLists.txt", "C/C++ (CMake)"),
        ("Makefile", "make"),
        ("Gemfile", "Ruby (Bundler)"),
        ("composer.json", "PHP (Composer)"),
        ("mix.exs", "Elixir (Mix)"),
        ("Package.swift", "Swift (SwiftPM)"),
    ];
    let mut found: Vec<&str> = KNOWN.iter().filter(|(f, _)| root.join(f).exists()).map(|(_, d)| *d).collect();
    if let Ok(rd) = std::fs::read_dir(root) {
        let names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        if names.iter().any(|n| n.ends_with(".sln") || n.ends_with(".csproj")) {
            found.push(".NET (dotnet)");
        }
    }
    let git = if root.join(".git").exists() { "a git repository" } else { "not a git repository" };
    let built = if found.is_empty() { "no recognised build files".to_string() } else { found.join(", ") };
    let mut s = format!("Project root: {} ({git}). Build files: {built}.", root.display());
    if let Some(t) = python_tests(root) {
        s.push(' ');
        s.push_str(&t);
    }
    s
}

/// Where the project's Python tests are and how they run, from what its test files import.
fn python_tests(root: &Path) -> Option<String> {
    let mut files = Vec::new();
    for dir in [root.to_path_buf(), root.join("tests"), root.join("test")] {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n.ends_with(".py") && (n.starts_with("test") || n.ends_with("_test.py")) {
                    files.push(e.path());
                }
            }
        }
    }
    files.sort();
    let texts: Vec<String> = files.iter().take(30).filter_map(|p| std::fs::read_to_string(p).ok()).collect();
    if texts.is_empty() {
        return None;
    }
    const SHOWN: usize = 8;
    let mut names: Vec<String> = files
        .iter()
        .take(SHOWN)
        .map(|p| p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/"))
        .collect();
    if files.len() > SHOWN {
        names.push(format!("and {} more", files.len() - SHOWN));
    }
    let run = if texts.iter().any(|t| t.contains("import pytest") || t.contains("@pytest")) {
        "They use pytest (python3 -m pytest)."
    } else if texts.iter().any(|t| t.contains("unittest")) {
        "They use unittest: run them with python3 -m unittest (pytest may not be installed)."
    } else {
        ""
    };
    Some(format!(
        "Python tests are in {}; new tests go in these files (or a new test file beside them), not in the code \
         they test. {run}",
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_something_sensible() {
        let p = Platform::detect();
        assert_eq!(p.os, std::env::consts::OS);
        assert!(p.shell.program.exists() || cfg!(windows), "{:?}", p.shell);
        let d = p.describe();
        assert!(d.contains("Shell:"), "{d}");
        if cfg!(windows) {
            assert!(p.shell.is_powershell() || p.shell.name == "cmd");
        } else {
            assert!(!p.shell.is_powershell());
        }
    }

    #[test]
    fn project_facts_name_build_files() {
        let d = std::env::temp_dir().join(format!("crimson-facts-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        std::fs::write(d.join("Makefile"), "").unwrap();
        let f = project_facts(&d);
        assert!(f.contains("Rust (cargo), make"), "{f}");
        assert!(f.contains("not a git repository"), "{f}");
        assert!(!f.contains("Python tests"), "{f}");
        std::fs::create_dir_all(d.join("tests")).unwrap();
        std::fs::write(d.join("test_a.py"), "import unittest\n").unwrap();
        std::fs::write(d.join("tests/test_b.py"), "import unittest\n").unwrap();
        let f = project_facts(&d);
        assert!(f.contains("Python tests are in test_a.py, tests/test_b.py; new tests go in these files"), "{f}");
        assert!(f.contains("They use unittest"), "{f}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

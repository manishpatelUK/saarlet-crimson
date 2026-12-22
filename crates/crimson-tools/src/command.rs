//! `run_command`: runs a command through the detected shell in the project folder.
//!
//! Output (standard output and error, interleaved as they arrive) is stripped of terminal escapes and
//! shortened to its head and tail for the model; the full output is written to a file when it was
//! cut. A timeout or a stop kills the whole process tree, not just the shell.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use crate::platform::Shell;
use crate::shorten;

pub const DEFAULT_TIMEOUT: u64 = 120;
pub const MAX_TIMEOUT: u64 = 1800;

#[derive(Debug, Clone, Default)]
pub struct CommandResult {
    /// Exit code; `None` when killed (timeout or stop) or ended by a signal.
    pub code: Option<i32>,
    pub timed_out: bool,
    pub stopped: bool,
    pub output: String,
    pub elapsed: Duration,
}

/// Runs `command` in `cwd`. `cancel` stops it.
pub async fn run(
    shell: &Shell,
    command: &str,
    cwd: &Path,
    timeout: Duration,
    cancel: &CancellationToken,
) -> std::io::Result<CommandResult> {
    let mut cmd = tokio::process::Command::new(&shell.program);
    cmd.args(&shell.args)
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Plain output, no pagers waiting for a key.
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("CRIMSON", "1")
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let start = Instant::now();
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(tokio::spawn(pump(out, buf.clone())));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(tokio::spawn(pump(err, buf.clone())));
    }
    let (mut timed_out, mut stopped) = (false, false);
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = tokio::time::sleep(timeout) => { timed_out = true; None }
        _ = cancel.cancelled() => { stopped = true; None }
    };
    let code = match status {
        Some(s) => s.code(),
        None => {
            kill_tree(pid, &mut child).await;
            None
        }
    };
    // Give the readers a moment to drain what the process wrote before it ended.
    for r in readers {
        let _ = tokio::time::timeout(Duration::from_secs(2), r).await;
    }
    let raw = buf.lock().unwrap().clone();
    let output = shorten::strip_ansi(&String::from_utf8_lossy(&raw));
    Ok(CommandResult { code, timed_out, stopped, output, elapsed: start.elapsed() })
}

/// Copies a pipe into the shared buffer until it closes. Keeps at most 8 MB: the model sees the
/// head and tail anyway.
async fn pump(mut r: impl tokio::io::AsyncRead + Unpin, buf: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0u8; 8192];
    while let Ok(n) = r.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let mut b = buf.lock().unwrap();
        if b.len() < 8 << 20 {
            b.extend_from_slice(&chunk[..n]);
        }
    }
}

async fn kill_tree(pid: Option<u32>, child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        // The command runs in its own process group: signal all of it.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGTERM);
        }
        if tokio::time::timeout(Duration::from_millis(500), child.wait()).await.is_err() {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
    #[cfg(windows)]
    if let Some(pid) = pid {
        let _ = tokio::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

/// The text the model gets for a finished command; writes the full output to `full_dir` when it
/// had to be shortened.
fn missing_python_module(output: &str) -> Option<String> {
    let at = output.find("No module named ")?;
    let rest = &output[at + 16..];
    let name: String = rest
        .trim_start_matches(['\'', '"'])
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
        .collect();
    (!name.is_empty()).then_some(name)
}

pub fn report(
    command: &str,
    r: &CommandResult,
    timeout: Duration,
    full_dir: Option<&Path>,
    root: &Path,
) -> (String, Option<PathBuf>) {
    let (short, cut) = shorten::head_tail(&r.output, 80, 80, 12_000);
    let mut saved = None;
    if cut && let Some(dir) = full_dir {
        let _ = std::fs::create_dir_all(dir);
        let name = format!(
            "command-{}.txt",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
        );
        let path = dir.join(name);
        if std::fs::write(&path, format!("$ {command}\n{}", r.output)).is_ok() {
            saved = Some(path);
        }
    }
    let status = if r.timed_out {
        format!(
            "timed out after {} s and was stopped (pass a longer timeout_seconds if it needs longer)",
            timeout.as_secs()
        )
    } else if r.stopped {
        "stopped by the user".to_string()
    } else {
        match r.code {
            Some(0) => "exit code 0".to_string(),
            Some(c) => format!("exit code {c}"),
            None => "ended by a signal".to_string(),
        }
    };
    let mut text = format!("{status}, {:.1} s", r.elapsed.as_secs_f32());
    let local = missing_python_module(&r.output).filter(|m| {
        let top = m.split('.').next().unwrap_or(m);
        root.join(top).is_dir() || root.join(format!("{top}.py")).is_file()
    });
    if let Some(m) = &local {
        text.push_str(&crate::platform::local_python(&format!(
            "\n`{m}` is in the project, but Python did not find it from where the command ran. Run from the \
             project root and name modules, not file paths: python3 -m unittest finds the test files itself."
        )));
    } else if let Some(m) = missing_python_module(&r.output) {
        text.push_str(&crate::platform::local_python(&format!(
            "\nThe Python module `{m}` is not installed. Do not install packages unless the user asked: do it \
             another way (tests that use unittest run with python3 -m unittest), or ask the user."
        )));
    }
    // 127 from a POSIX shell; PowerShell and cmd exit with 1 and say "is not recognized".
    if r.code == Some(127) || (r.code == Some(1) && r.output.contains("is not recognized as")) {
        text.push_str(&crate::platform::local_python(
            "\nThe command was not found: it may not be installed. Do the same another way (another tool, or \
             python3 -m … for a Python tool), or ask the user.",
        ));
    }
    if short.trim().is_empty() {
        text.push_str("\n(no output)");
    } else {
        text.push('\n');
        text.push_str(&short);
    }
    if let Some(p) = &saved {
        text.push_str(&format!("\n(full output: {})", p.display()));
    }
    (text, saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_python_modules_are_named() {
        assert_eq!(missing_python_module("/x/python3.15: No module named pytest").as_deref(), Some("pytest"));
        assert_eq!(
            missing_python_module("ModuleNotFoundError: No module named 'requests'").as_deref(),
            Some("requests")
        );
        assert_eq!(missing_python_module("all good"), None);
    }
    use crate::platform::Platform;

    fn shell() -> Shell {
        Platform::detect().shell
    }

    #[tokio::test]
    async fn output_and_exit_code() {
        let cmd = if cfg!(windows) { "echo hello; exit 3" } else { "echo hello; echo oops >&2; exit 3" };
        let r = run(&shell(), cmd, &std::env::temp_dir(), Duration::from_secs(20), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r.code, Some(3));
        assert!(r.output.contains("hello"), "{:?}", r.output);
        let (text, _) = report(cmd, &r, Duration::from_secs(20), None, &std::env::temp_dir());
        assert!(text.starts_with("exit code 3"), "{text}");
    }

    #[test]
    fn a_module_in_the_project_is_not_called_missing() {
        let root = std::env::temp_dir().join(format!("crimson-localmod-{}", std::process::id()));
        std::fs::create_dir_all(root.join("textkit")).unwrap();
        let r = CommandResult {
            code: Some(1),
            output: "ModuleNotFoundError: No module named 'textkit'".into(),
            ..Default::default()
        };
        let (text, _) = report("python3 textkit/test_strings.py", &r, Duration::from_secs(1), None, &root);
        assert!(text.contains("`textkit` is in the project") && !text.contains("not installed"), "{text}");
        let r = CommandResult { output: "No module named 'pytest'".into(), ..r };
        let (text, _) = report("python3 -m pytest", &r, Duration::from_secs(1), None, &root);
        assert!(text.contains("The Python module `pytest` is not installed"), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_kills_the_whole_tree() {
        let marker = std::env::temp_dir().join(format!("crimson-orphan-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        // A child of the shell that would write the marker after 2 s, unless it is killed with the shell.
        let cmd = format!("(sleep 2; touch {}) & sleep 30", marker.display());
        let r = run(&shell(), &cmd, &std::env::temp_dir(), Duration::from_millis(300), &CancellationToken::new())
            .await
            .unwrap();
        assert!(r.timed_out && r.code.is_none());
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!marker.exists(), "the background child survived the timeout");
    }

    #[tokio::test]
    async fn stop_ends_it() {
        let cancel = CancellationToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            c2.cancel();
        });
        let cmd = if cfg!(windows) { "Start-Sleep -Seconds 30" } else { "sleep 30" };
        let t = Instant::now();
        let r = run(&shell(), cmd, &std::env::temp_dir(), Duration::from_secs(60), &cancel).await.unwrap();
        assert!(r.stopped);
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn long_output_is_saved_whole() {
        let out: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let r = CommandResult {
            code: Some(0),
            timed_out: false,
            stopped: false,
            output: out,
            elapsed: Duration::from_secs(1),
        };
        let dir = std::env::temp_dir().join(format!("crimson-full-{}", std::process::id()));
        let (text, saved) = report("seq", &r, Duration::from_secs(1), Some(&dir), &dir);
        assert!(text.contains("lines left out"), "{text}");
        assert!(std::fs::read_to_string(saved.unwrap()).unwrap().contains("line 999"));
    }
}

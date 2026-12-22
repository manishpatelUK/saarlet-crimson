//! The tools an agent can call: their specs for the model, argument checking, and running them.
//!
//! Running a tool has two steps. [`prepare`] checks the arguments and works out what the call would
//! do (for an edit: the new file text), so the caller can ask the user with the real diff in front of
//! them. [`Prepared::execute`] then does it. Errors are written for the model: they say what to do
//! instead.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::command;
use crate::fence::Fence;
use crate::platform::Platform;
use crate::shorten;

/// Where tools run.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub fence: Fence,
    pub platform: Platform,
    /// Where full command output is kept when the model gets a shortened copy.
    pub output_dir: Option<PathBuf>,
    /// Files read or written in this session: write_file replaces only those.
    pub seen: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<PathBuf>>>,
}

impl Workspace {
    pub fn new(fence: Fence, platform: Platform, output_dir: Option<PathBuf>) -> Workspace {
        Workspace { fence, platform, output_dir, seen: Default::default() }
    }

    pub fn root(&self) -> &Path {
        self.fence.root()
    }

    fn saw(&self, p: &Path) {
        self.seen.lock().unwrap().insert(p.to_path_buf());
    }
}

/// A tool's description for the model.
#[derive(Debug, Clone)]
pub struct Spec {
    pub name: &'static str,
    pub description: String,
    pub parameters: Value,
}

/// The names of the tools in this crate.
pub const READ_FILE: &str = "read_file";
pub const LIST_FILES: &str = "list_files";
pub const GLOB: &str = "glob";
pub const GREP: &str = "grep";
pub const EDIT: &str = "edit";
pub const WRITE_FILE: &str = "write_file";
pub const RUN_COMMAND: &str = "run_command";

/// Specs for the named tools (unknown names are skipped).
pub fn specs(names: &[&str], ws: &Workspace) -> Vec<Spec> {
    names.iter().filter_map(|n| spec(n, ws)).collect()
}

fn spec(name: &str, ws: &Workspace) -> Option<Spec> {
    let s = |name: &'static str, description: &str, parameters: Value| Spec {
        name,
        description: description.to_string(),
        parameters,
    };
    Some(match name {
        READ_FILE => s(
            READ_FILE,
            "Read a text file. Lines come numbered. Reads up to 400 lines per call: use start_line and end_line for more.",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "File path, relative to the project root"},
                "start_line": {"type": "integer", "minimum": 1},
                "end_line": {"type": "integer", "minimum": 1}
            }, "required": ["path"]}),
        ),
        LIST_FILES => s(
            LIST_FILES,
            "List files and folders (skips what .gitignore ignores).",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "Folder, relative to the project root (default: the root)"},
                "depth": {"type": "integer", "minimum": 1, "maximum": 6, "description": "How many levels (default 2)"}
            }}),
        ),
        GLOB => s(
            GLOB,
            "Find files whose path matches a glob pattern, e.g. **/*.rs or src/**/test_*.py.",
            json!({"type": "object", "properties": {"pattern": {"type": "string"}}, "required": ["pattern"]}),
        ),
        GREP => s(
            GREP,
            "Search file contents with a regular expression. Returns matching lines as path:line: text.",
            json!({"type": "object", "properties": {
                "pattern": {"type": "string", "description": "Regular expression (Rust regex syntax)"},
                "path": {"type": "string", "description": "File or folder to search (default: the project)"},
                "glob": {"type": "string", "description": "Only files matching this glob, e.g. *.py"},
                "ignore_case": {"type": "boolean"}
            }, "required": ["pattern"]}),
        ),
        EDIT => s(
            EDIT,
            "Replace text in a file. old_text must match the file exactly (including indentation) and occur exactly once; include surrounding lines to make it unique. Read the file first.",
            json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "old_text": {"type": "string"},
                "new_text": {"type": "string"},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence (for renames)"}
            }, "required": ["path", "old_text", "new_text"]}),
        ),
        WRITE_FILE => s(
            WRITE_FILE,
            "Create a file, or replace a whole file. Prefer edit for changes to existing files.",
            json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "content": {"type": "string"}
            }, "required": ["path", "content"]}),
        ),
        RUN_COMMAND => s(
            RUN_COMMAND,
            &format!(
                "Run a shell command in the project folder ({}). Use it to build, run tests and inspect the system. Output is shortened to its start and end. Do not start servers or commands that wait for input.",
                ws.platform.shell.name
            ),
            json!({"type": "object", "properties": {
                "command": {"type": "string"},
                "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": command::MAX_TIMEOUT, "description": "Default 120"}
            }, "required": ["command"]}),
        ),
        _ => return None,
    })
}

/// A file change a tool would make or made.
#[derive(Debug, Clone, PartialEq)]
pub struct FileChange {
    pub path: PathBuf,
    /// Relative to the project root, `/` separators.
    pub rel: String,
    /// `None`: the file did not exist.
    pub before: Option<String>,
    pub after: String,
}

impl FileChange {
    /// Lines added and removed.
    pub fn counts(&self) -> (usize, usize) {
        crate::diff::counts(self.before.as_deref().unwrap_or(""), &self.after)
    }

    pub fn diff(&self) -> String {
        crate::diff::unified(&self.rel, self.before.as_deref(), &self.after)
    }
}

/// What a prepared call will do, for permission and display.
#[derive(Debug, Clone)]
pub enum Effect {
    /// Reads only.
    Read,
    Change(FileChange),
    Command {
        command: String,
        timeout: Duration,
    },
    /// Reaches a web host (the web tools, run by the agent, not here).
    Web {
        host: String,
        what: String,
    },
}

#[derive(Debug, Clone)]
pub struct Prepared {
    pub name: String,
    pub effect: Effect,
    /// One line for the transcript, e.g. "read_file src/main.rs (lines 1-120)".
    pub title: String,
    args: Value,
}

/// The result of a call.
#[derive(Debug, Clone)]
pub struct Output {
    /// What the model gets.
    pub content: String,
    /// One line for the transcript.
    pub summary: String,
    pub error: bool,
    pub change: Option<FileChange>,
}

impl Output {
    pub fn error(msg: impl Into<String>) -> Self {
        let m = msg.into();
        Output { summary: shorten::line(&m, 120), content: format!("Error: {m}"), error: true, change: None }
    }
}

fn str_arg<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    a.get(k).and_then(|v| v.as_str()).ok_or_else(|| format!("missing argument `{k}` (a string)"))
}

fn opt_u64(a: &Value, k: &str) -> Option<u64> {
    a.get(k).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
}

/// Checks a call's arguments and works out its effect. `Err` is a message for the model.
pub fn prepare(name: &str, arguments: &str, ws: &Workspace) -> Result<Prepared, String> {
    let args: Value = if arguments.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(arguments)
            .map_err(|e| format!("the arguments are not valid JSON ({e}); send a JSON object"))?
    };
    if !args.is_object() {
        return Err("the arguments must be a JSON object".into());
    }
    let p = |effect: Effect, title: String| Prepared { name: name.to_string(), effect, title, args: args.clone() };
    match name {
        READ_FILE => {
            let path = str_arg(&args, "path")?;
            ws.fence.resolve(path)?;
            Ok(p(Effect::Read, format!("read {path}")))
        }
        LIST_FILES => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            ws.fence.resolve(path)?;
            Ok(p(Effect::Read, format!("list {path}")))
        }
        GLOB => Ok(p(Effect::Read, format!("glob {}", str_arg(&args, "pattern")?))),
        GREP => {
            let pat = str_arg(&args, "pattern")?;
            regex::RegexBuilder::new(pat)
                .build()
                .map_err(|e| format!("the pattern is not a valid regular expression: {e}"))?;
            if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                ws.fence.resolve(path)?;
            }
            Ok(p(Effect::Read, format!("grep {pat}")))
        }
        EDIT => {
            let path = str_arg(&args, "path")?;
            let old = str_arg(&args, "old_text")?;
            let new = str_arg(&args, "new_text")?;
            let all = args.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false);
            let abs = ws.fence.resolve(path)?;
            let before = read_text(&abs).map_err(|e| format!("{path}: {e}"))?;
            let fixed;
            let new = if path.ends_with(".py") {
                fixed = docstring_quotes(new);
                fixed.as_str()
            } else {
                new
            };
            let after = match apply_edit(&before, old, new, all) {
                Ok(a) => a,
                // Models sometimes copy read_file's line numbers into old_text.
                Err(e) => match (strip_line_numbers(old), strip_line_numbers(new)) {
                    (Some(o), n) => apply_edit(&before, &o, &n.unwrap_or_else(|| new.to_string()), all)
                        .map_err(|_| format!("{path}: {e}"))?,
                    _ => return Err(format!("{path}: {e}")),
                },
            };
            if after == before {
                return Err(format!("{path}: this edit changes nothing (new_text gives the same file)"));
            }
            // Small models often put the whole file in new_text but only part of it in old_text, which
            // leaves the file with two copies (and they resend a refused edit as it is, so this holds).
            if !all && let Some(line) = repeated_block(&before, old, new) {
                return Err(format!(
                    "{path}: new_text repeats lines that are already in the file outside old_text (line {line} \
                     on), so the file would have them twice; it may already have what you are adding: read it. \
                     Put in new_text only what replaces old_text: to add code, make old_text the lines it goes \
                     after and new_text those lines plus the new code. To repeat code on purpose, change it or add \
                     it in smaller pieces."
                ));
            }
            let change = FileChange { rel: ws.fence.relative(&abs), path: abs, before: Some(before), after };
            let (a, r) = change.counts();
            Ok(p(Effect::Change(change), format!("edit {path} (+{a} −{r})")))
        }
        WRITE_FILE => {
            let path = str_arg(&args, "path")?;
            let content = str_arg(&args, "content")?;
            let abs = ws.fence.resolve(path)?;
            if abs.is_dir() {
                return Err(format!("{path} is a folder"));
            }
            let before = if abs.exists() { Some(read_text(&abs).map_err(|e| format!("{path}: {e}"))?) } else { None };
            if before.as_deref().is_some_and(|b| !b.trim().is_empty()) && !ws.seen.lock().unwrap().contains(&abs) {
                return Err(format!(
                    "{path} already exists and you have not read it: write_file would replace all of it. Read it \
                     first, then use edit to change part of it"
                ));
            }
            let verb = if before.is_some() { "write" } else { "create" };
            let content = if path.ends_with(".py") { docstring_quotes(content) } else { content.to_string() };
            let change = FileChange { rel: ws.fence.relative(&abs), path: abs, before, after: content };
            let (a, r) = change.counts();
            Ok(p(Effect::Change(change), format!("{verb} {path} (+{a} −{r})")))
        }
        RUN_COMMAND => {
            let c = str_arg(&args, "command")?.trim().to_string();
            if c.is_empty() {
                return Err("the command is empty".into());
            }
            let t =
                opt_u64(&args, "timeout_seconds").unwrap_or(command::DEFAULT_TIMEOUT).clamp(1, command::MAX_TIMEOUT);
            Ok(p(Effect::Command { command: c.clone(), timeout: Duration::from_secs(t) }, format!("$ {c}")))
        }
        other => Err(format!("there is no tool named `{other}`")),
    }
}

impl Prepared {
    /// Does it. File changes are written here; the caller has already asked when it had to.
    pub async fn execute(&self, ws: &Workspace, cancel: &CancellationToken) -> Output {
        match self.run(ws, cancel).await {
            Ok(o) => o,
            Err(e) => Output::error(e),
        }
    }

    async fn run(&self, ws: &Workspace, cancel: &CancellationToken) -> Result<Output, String> {
        let a = &self.args;
        match (&self.effect, self.name.as_str()) {
            (Effect::Change(c), _) => {
                // The file must still be as it was when the change was worked out.
                let now = if c.path.exists() { Some(read_text(&c.path).map_err(|e| e.to_string())?) } else { None };
                if now != c.before {
                    return Err(format!("{} changed since it was read; read it again and redo the edit", c.rel));
                }
                if let Some(d) = c.path.parent() {
                    std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", c.rel))?;
                }
                write_atomic(&c.path, &c.after).map_err(|e| format!("{}: {e}", c.rel))?;
                ws.saw(&c.path);
                let (add, rem) = c.counts();
                let verb = if c.before.is_none() { "created" } else { "edited" };
                let gone = removed_definitions(c.before.as_deref().unwrap_or(""), &c.after);
                let warning = if gone.is_empty() {
                    String::new()
                } else {
                    format!(
                        " This removed the definition of {}: if that was not intended, put it back now.",
                        gone.join(", ")
                    )
                };
                Ok(Output {
                    content: format!(
                        "{verb} {} (+{add} −{rem} lines).{warning} When your changes are done, check them with \
                         run_command (tests, build or the script) before you answer.",
                        c.rel
                    ),
                    summary: format!("{verb} {} (+{add} −{rem})", c.rel),
                    error: false,
                    change: Some(c.clone()),
                })
            }
            (Effect::Command { command, timeout }, _) => {
                let r = command::run(&ws.platform.shell, command, ws.root(), *timeout, cancel)
                    .await
                    .map_err(|e| format!("could not start {}: {e}", ws.platform.shell.program.display()))?;
                let (content, _) = command::report(command, &r, *timeout, ws.output_dir.as_deref(), ws.root());
                let first_line = command.lines().next().unwrap_or_default();
                let summary = format!(
                    "{} — {}",
                    shorten::line(&format!("$ {first_line}"), 80),
                    content.lines().next().unwrap_or_default()
                );
                let error = r.code != Some(0);
                Ok(Output { content, summary, error, change: None })
            }
            (Effect::Read, READ_FILE) => {
                read_file(ws, str_arg(a, "path")?, opt_u64(a, "start_line"), opt_u64(a, "end_line"))
            }
            (Effect::Read, LIST_FILES) => {
                list_files(ws, a.get("path").and_then(|v| v.as_str()).unwrap_or("."), opt_u64(a, "depth").unwrap_or(2))
            }
            (Effect::Read, GLOB) => glob(ws, str_arg(a, "pattern")?),
            (Effect::Read, GREP) => grep(
                ws,
                str_arg(a, "pattern")?,
                a.get("path").and_then(|v| v.as_str()),
                a.get("glob").and_then(|v| v.as_str()),
                a.get("ignore_case").and_then(|v| v.as_bool()).unwrap_or(false),
            ),
            (Effect::Read, other) => Err(format!("there is no tool named `{other}`")),
            (Effect::Web { .. }, other) => Err(format!("`{other}` is not run here")),
        }
    }
}

/// Reads a text file; refuses binary files and huge ones.
fn read_text(p: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(p).map_err(|e| e.to_string())?;
    if meta.is_dir() {
        return Err("is a folder (use list_files)".into());
    }
    if meta.len() > 4 << 20 {
        return Err(format!("is {} MB, too large to work on as text", meta.len() >> 20));
    }
    let bytes = std::fs::read(p).map_err(|e| e.to_string())?;
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return Err("is a binary file".into());
    }
    String::from_utf8(bytes).map_err(|_| "is not UTF-8 text".into())
}

fn write_atomic(p: &Path, text: &str) -> std::io::Result<()> {
    let tmp = p.with_file_name(format!(".{}.crimson-tmp", p.file_name().and_then(|n| n.to_str()).unwrap_or("file")));
    std::fs::write(&tmp, text)?;
    // Keep the file's permissions (an executable script stays executable).
    if let Ok(m) = std::fs::metadata(p) {
        let _ = std::fs::set_permissions(&tmp, m.permissions());
    }
    std::fs::rename(&tmp, p).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The edit itself: `old` must occur exactly once (or `all`). Keeps the file's line endings.
/// A short title for a past call, from its arguments alone (no files are read).
pub fn title_of(name: &str, arguments: &str) -> String {
    let args: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let a = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let t = match name {
        READ_FILE => format!("read {}", a("path")),
        LIST_FILES => format!("list {}", if a("path").is_empty() { ".".into() } else { a("path") }),
        GLOB => format!("glob {}", a("pattern")),
        GREP => format!("grep {}", a("pattern")),
        EDIT => format!("edit {}", a("path")),
        WRITE_FILE => format!("write {}", a("path")),
        RUN_COMMAND => format!("$ {}", a("command").lines().next().unwrap_or("")),
        other => other.to_string(),
    };
    shorten::line(&t, 120)
}

pub fn apply_edit(text: &str, old: &str, new: &str, all: bool) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_text is empty; to create a file use write_file".into());
    }
    let crlf = text.contains("\r\n");
    let (old, new) = if crlf && !old.contains("\r\n") {
        (old.replace('\n', "\r\n"), new.replace('\n', "\r\n"))
    } else {
        (old.to_string(), new.to_string())
    };
    let n = text.matches(&old).count();
    if n == 0
        && let Some((start, end, new)) = collapsed_quotes(text, &old, &new)
    {
        return Ok(format!("{}{}{}", &text[..start], new, &text[end..]));
    }
    match n {
        0 => match loose_match(text, &old) {
            Loose::One { start, end, delta: Some((from, to)) } => {
                // Only the indentation differed, the same way on every line: re-indent the new text.
                let nl = if crlf { "\r\n" } else { "\n" };
                let new = new
                    .split(nl)
                    .map(|l| match l.strip_prefix(from.as_str()) {
                        Some(rest) if !l.trim().is_empty() => format!("{to}{rest}"),
                        _ => l.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(nl);
                Ok(format!("{}{}{}", &text[..start], new, &text[end..]))
            }
            Loose::One { start, end, delta: None } => Err(format!(
                "old_text was not found exactly. Ignoring indentation it matches these lines; copy them exactly \
                 (with their indentation) into old_text, and indent new_text the same way:\n{}",
                &text[start..end]
            )),
            Loose::None | Loose::Many => Err(not_found_hint(text, &old)),
        },
        1 => Ok(text.replacen(&old, &new, 1)),
        _ if all => Ok(text.replace(&old, &new)),
        _ => Err(format!(
            "old_text occurs {n} times; add surrounding lines so it occurs once, or set replace_all to change them all"
        )),
    }
}

/// Some models write a Python docstring's closing `"""` as a single `"` in a tool call. When `old`
/// matches the text exactly once with each lone `"` read as `"` or `"""`, the matched range, and
/// `new` with the same quotes restored: lines it shares with `old` get the file's version, and a
/// docstring line that opens with `"""` but ends with a lone `"` gets its `"""` back.
fn collapsed_quotes(text: &str, old: &str, new: &str) -> Option<(usize, usize, String)> {
    if !text.contains("\"\"\"") || !old.contains('"') {
        return None;
    }
    let mut pattern = String::new();
    let mut chars = old.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            pattern.push_str(&regex::escape(&c.to_string()));
            continue;
        }
        let mut run = 1;
        while chars.peek() == Some(&'"') {
            chars.next();
            run += 1;
        }
        if run == 1 {
            pattern.push_str("\"(?:\"\")?");
        } else {
            pattern.push_str(&"\"".repeat(run));
        }
    }
    let re = regex::Regex::new(&pattern).ok()?;
    let mut found = re.find_iter(text);
    let m = found.next()?;
    if found.next().is_some() {
        return None;
    }
    let real = m.as_str();
    let fixes: std::collections::HashMap<&str, &str> =
        old.split('\n').zip(real.split('\n')).filter(|(o, r)| o != r).collect();
    let new = new
        .split('\n')
        .map(|l| match fixes.get(l) {
            Some(r) => r.to_string(),
            None => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some((m.start(), m.end(), docstring_quotes(&new)))
}

/// Python source with each docstring line that opens with `"""` but ends with a lone `"` (a model's
/// slip, never valid as written) closed with `"""`.
pub fn docstring_quotes(src: &str) -> String {
    if !src.contains("\"\"\"") {
        return src.to_string();
    }
    src.split('\n')
        .map(|l| {
            let t = l.trim_end();
            let body = t.trim_start();
            if body.len() > 4
                && body.starts_with("\"\"\"")
                && body.ends_with('"')
                && !body.ends_with("\"\"\"")
                && body.matches('"').count() == 4
            {
                format!("{t}\"\"{}", &l[t.len()..])
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `old_text` with read_file's `12│` prefixes removed, if every non-empty line has one.
fn strip_line_numbers(s: &str) -> Option<String> {
    let re = {
        use std::sync::OnceLock;
        static RE: OnceLock<regex::Regex> = OnceLock::new();
        RE.get_or_init(|| regex::Regex::new(r"^\s*\d+│").expect("re"))
    };
    let lines: Vec<&str> = s.split('\n').collect();
    if !lines.iter().filter(|l| !l.is_empty()).all(|l| re.is_match(l)) || lines.iter().all(|l| l.is_empty()) {
        return None;
    }
    Some(lines.iter().map(|l| re.replace(l, "").into_owned()).collect::<Vec<_>>().join("\n"))
}

enum Loose {
    None,
    Many,
    /// One match ignoring indentation: its byte range in the text and, when every non-blank line's
    /// indentation differs the same way, (the old_text's prefix, the file's prefix).
    One {
        start: usize,
        end: usize,
        delta: Option<(String, String)>,
    },
}

/// Matches `old` line by line ignoring leading whitespace (and trailing spaces).
fn loose_match(text: &str, old: &str) -> Loose {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let old_lines: Vec<&str> = old.trim_end_matches(['\r', '\n']).split(nl).collect();
    if old_lines.iter().all(|l| l.trim().is_empty()) {
        return Loose::None;
    }
    // Byte offsets of each line of the text.
    let mut starts = vec![0];
    for (i, _) in text.match_indices(nl) {
        starts.push(i + nl.len());
    }
    let lines: Vec<&str> = text.split(nl).collect();
    let mut found = None;
    for i in 0..lines.len() {
        if i + old_lines.len() > lines.len() {
            break;
        }
        if old_lines.iter().zip(&lines[i..]).all(|(o, l)| o.trim() == l.trim()) {
            if found.is_some() {
                return Loose::Many;
            }
            found = Some(i);
        }
    }
    let Some(i) = found else { return Loose::None };
    let k = old_lines.len();
    let start = starts[i];
    // Keep the line break after the last line only if old_text had one.
    let end = if old.ends_with('\n') {
        starts.get(i + k).copied().unwrap_or(text.len())
    } else {
        starts[i + k - 1] + lines[i + k - 1].len()
    };
    let indent = |l: &str| l[..l.len() - l.trim_start().len()].to_string();
    let mut delta: Option<(String, String)> = None;
    let mut consistent = true;
    for (o, l) in old_lines.iter().zip(&lines[i..i + k]) {
        if o.trim().is_empty() {
            continue;
        }
        let (oi, li) = (indent(o), indent(l));
        // Express the difference as a common-suffix change: strip the shared tail of both.
        let common = oi.chars().rev().zip(li.chars().rev()).take_while(|(a, b)| a == b).count();
        let d = (oi[..oi.len() - common].to_string(), li[..li.len() - common].to_string());
        match &delta {
            None => delta = Some(d),
            Some(x) if *x == d => {}
            _ => consistent = false,
        }
    }
    let delta = delta.filter(|_| consistent);
    Loose::One { start, end, delta }
}

/// Explains a failed match: the closest line, when indentation or spacing is the problem.
fn not_found_hint(text: &str, old: &str) -> String {
    let first = old.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    if !first.is_empty() {
        for (i, l) in text.lines().enumerate() {
            if l.trim() == first || squash(l) == squash(first) {
                return format!(
                    "old_text was not found exactly. Line {} has similar text: {:?}. Read the file and copy the text exactly, including indentation",
                    i + 1,
                    shorten::line(l, 200)
                );
            }
        }
    }
    "old_text was not found in the file; read the file and copy the text exactly".into()
}

/// Names defined (functions, classes, types) in `before` but not in `after`.
/// Where in `before` a block of `new` starts that is already in the file outside `old`: four lines
/// in a row (blank lines aside) with some substance, not in `old`, that include a definition line
/// (`def`, `class`, `fn` …), so applying it would define something twice. Lines shared by similar
/// code (a test's setup, say) do not count. None if there is no such block.
fn repeated_block(before: &str, old: &str, new: &str) -> Option<usize> {
    const RUN: usize = 4;
    let lines = |t: &str| -> Vec<(usize, String)> {
        t.lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
            .map(|(i, l)| (i + 1, l.trim_end().to_string()))
            .collect()
    };
    let windows = |ls: &[(usize, String)]| -> Vec<(usize, Vec<String>)> {
        ls.windows(RUN).map(|w| (w[0].0, w.iter().map(|(_, l)| l.clone()).collect())).collect()
    };
    let definition = {
        use std::sync::OnceLock;
        static RE: OnceLock<regex::Regex> = OnceLock::new();
        RE.get_or_init(|| {
            regex::Regex::new(
                r"^\s*(pub(\([^)]*\))?\s+|export\s+|async\s+|static\s+|public\s+|private\s+)*(def|class|fn|function|func|impl|struct|enum|trait|interface|type)\s",
            )
            .expect("re")
        })
    };
    let substantial = |w: &[String]| {
        w.iter().filter(|l| l.trim().len() >= 8).count() >= 2 && w.iter().any(|l| definition.is_match(l))
    };
    let old_w: std::collections::HashSet<Vec<String>> = windows(&lines(old)).into_iter().map(|(_, w)| w).collect();
    let before_w = windows(&lines(before));
    for (_, w) in windows(&lines(new)) {
        if old_w.contains(&w) || !substantial(&w) {
            continue;
        }
        if let Some((at, _)) = before_w.iter().find(|(_, b)| *b == w) {
            return Some(*at);
        }
    }
    None
}

fn removed_definitions(before: &str, after: &str) -> Vec<String> {
    use std::sync::OnceLock;
    static DEF: OnceLock<regex::Regex> = OnceLock::new();
    let re = DEF.get_or_init(|| {
        regex::Regex::new(
            r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:export\s+)?(?:async\s+)?(?:def|fn|func|function|class|struct|enum|trait|interface)\s+([A-Za-z_][A-Za-z0-9_]*)",
        )
        .expect("definition pattern")
    });
    let names = |t: &str| re.captures_iter(t).map(|c| c[1].to_string()).collect::<std::collections::BTreeSet<_>>();
    let after = names(after);
    names(before).into_iter().filter(|n| !after.contains(n)).collect()
}

fn read_file(ws: &Workspace, path: &str, start: Option<u64>, end: Option<u64>) -> Result<Output, String> {
    const MAX: usize = 400;
    let abs = ws.fence.resolve(path)?;
    let text = read_text(&abs).map_err(|e| format!("{path} {e}"))?;
    ws.saw(&abs);
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let start = start.unwrap_or(1).max(1) as usize;
    if total == 0 {
        return Ok(Output {
            content: "(empty file)".into(),
            summary: format!("read {path} (empty)"),
            error: false,
            change: None,
        });
    }
    if start > total {
        return Err(format!("{path} has {total} lines; start_line {start} is past the end"));
    }
    // A short file comes whole even when a range was asked for: the lines around the range (a helper
    // above the function, say) are often what the question needs, and they cost little.
    const WHOLE_LINES: usize = 80;
    const WHOLE_CHARS: usize = 6_000;
    let ranged = start > 1 || end.is_some_and(|e| (e as usize) < total);
    let whole = ranged && total <= WHOLE_LINES && text.len() <= WHOLE_CHARS;
    let (start, end) = if whole { (1, Some(total as u64)) } else { (start, end) };
    let end = end.map(|e| e as usize).unwrap_or(start + MAX - 1).min(total).min(start + MAX - 1).max(start);
    let width = end.to_string().len();
    let mut out = String::new();
    // Also bounded in characters, so one read cannot fill a small model's context.
    const MAX_CHARS: usize = 24_000;
    let mut last = end;
    for (i, l) in lines[start - 1..end].iter().enumerate() {
        let line = format!("{:>width$}│{}\n", start + i, shorten::line(l, 500));
        if i > 0 && out.len() + line.len() > MAX_CHARS {
            last = start + i - 1;
            break;
        }
        out.push_str(&line);
    }
    let end = last;
    if whole {
        out.push_str("(the whole file: it is short)");
    }
    if end < total || start > 1 {
        out.push_str(&format!("(lines {start}–{end} of {total}"));
        if end < total {
            out.push_str(&format!("; read more with start_line {}", end + 1));
        }
        out.push(')');
    }
    Ok(Output {
        content: out,
        summary: if start == 1 && end == total {
            format!("read {path} ({total} lines)")
        } else {
            format!("read {path} (lines {start}–{end} of {total})")
        },
        error: false,
        change: None,
    })
}

fn walker(root: &Path) -> ignore::WalkBuilder {
    let mut w = ignore::WalkBuilder::new(root);
    w.hidden(false).git_ignore(true).git_global(false).git_exclude(true).parents(true).require_git(false);
    // Never descend into these, even without a .gitignore.
    w.filter_entry(|e| {
        let n = e.file_name().to_string_lossy();
        !(n == ".git" || n == ".crimson" || n == "node_modules" || n == "__pycache__" || n == ".venv")
    });
    w.sort_by_file_name(|a, b| a.cmp(b));
    w
}

fn list_files(ws: &Workspace, path: &str, depth: u64) -> Result<Output, String> {
    const MAX: usize = 300;
    let abs = ws.fence.resolve(path)?;
    if !abs.is_dir() {
        return Err(format!("{path} is not a folder"));
    }
    let mut out = Vec::new();
    let mut more = 0;
    for e in walker(&abs).max_depth(Some(depth.clamp(1, 6) as usize)).build().flatten() {
        if e.depth() == 0 {
            continue;
        }
        if out.len() >= MAX {
            more += 1;
            continue;
        }
        let rel = ws.fence.relative(e.path());
        let dir = e.file_type().is_some_and(|t| t.is_dir());
        out.push(if dir { format!("{rel}/") } else { rel });
    }
    let n = out.len();
    let mut content = if out.is_empty() { "(empty folder)".to_string() } else { out.join("\n") };
    if more > 0 {
        content.push_str(&format!("\n… and {more} more (list a subfolder, or use glob)"));
    }
    Ok(Output { content, summary: format!("list {path} ({} entries)", n + more), error: false, change: None })
}

fn glob(ws: &Workspace, pattern: &str) -> Result<Output, String> {
    const MAX: usize = 200;
    let pat = pattern.trim_start_matches("./");
    let g = globset::GlobBuilder::new(pat)
        .literal_separator(false)
        .build()
        .map_err(|e| format!("the glob pattern is not valid: {e}"))?
        .compile_matcher();
    // `*.rs` alone matches in any folder, as people expect.
    let g2 = if !pat.contains('/') {
        globset::Glob::new(&format!("**/{pat}")).ok().map(|g| g.compile_matcher())
    } else {
        None
    };
    let mut hits = Vec::new();
    for e in walker(ws.root()).build().flatten() {
        if !e.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = ws.fence.relative(e.path());
        if g.is_match(&rel) || g2.as_ref().is_some_and(|g| g.is_match(&rel)) {
            hits.push(rel);
        }
    }
    let n = hits.len();
    let mut content = if hits.is_empty() { "(no files match)".to_string() } else { hits[..n.min(MAX)].join("\n") };
    if n > MAX {
        content.push_str(&format!("\n… and {} more; narrow the pattern", n - MAX));
    }
    Ok(Output { content, summary: format!("glob {pattern} ({n} files)"), error: false, change: None })
}

fn grep(
    ws: &Workspace,
    pattern: &str,
    path: Option<&str>,
    file_glob: Option<&str>,
    ignore_case: bool,
) -> Result<Output, String> {
    const MAX: usize = 100;
    let re = regex::RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
        .map_err(|e| format!("the pattern is not a valid regular expression: {e}"))?;
    let start = match path {
        Some(p) => ws.fence.resolve(p)?,
        None => ws.root().to_path_buf(),
    };
    let fg = match file_glob {
        Some(g) => {
            let g = if g.contains('/') { g.to_string() } else { format!("**/{g}") };
            Some(globset::Glob::new(&g).map_err(|e| format!("the glob is not valid: {e}"))?.compile_matcher())
        }
        None => None,
    };
    let mut out = Vec::new();
    let (mut total, mut files) = (0usize, 0usize);
    for e in walker(&start).build().flatten() {
        if !e.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = ws.fence.relative(e.path());
        if fg.as_ref().is_some_and(|g| !g.is_match(&rel)) {
            continue;
        }
        let Ok(text) = read_text(e.path()) else { continue };
        let mut in_file = 0;
        for (i, l) in text.lines().enumerate() {
            if re.is_match(l) {
                total += 1;
                in_file += 1;
                if out.len() < MAX {
                    out.push(format!("{rel}:{}: {}", i + 1, shorten::line(l.trim_end(), 300)));
                }
            }
        }
        if in_file > 0 {
            files += 1;
        }
    }
    let mut content = if out.is_empty() { "(no matches)".to_string() } else { out.join("\n") };
    if total > MAX {
        content.push_str(&format!("\n… {total} matches in {files} files in all; narrow the pattern, path or glob"));
    }
    Ok(Output {
        content,
        summary: format!("grep {pattern} ({total} matches in {files} files)"),
        error: false,
        change: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_tolerate_a_consistent_indentation_slip() {
        let text = "class A:\n    def f(self):\n        return 1\n\n    def g(self):\n        return 2\n";
        // The model dropped the class's indentation on every line: re-indented and applied.
        let out = apply_edit(text, "def f(self):\n    return 1", "def f(self):\n    return 10", false).unwrap();
        assert_eq!(out, text.replace("return 1\n", "return 10\n"));
        // An inconsistent slip is not guessed: the error quotes the real lines to copy.
        let calc = "def add(a, b):\n    return a + b\n\n\ndef mean(xs):\n    return 0\n";
        let e = apply_edit(calc, "    return a + b\n\n\n    def mean(xs):", "x", false).unwrap_err();
        assert!(e.ends_with("    return a + b\n\n\ndef mean(xs):"), "{e}");
        // Ambiguous loose matches fall back to the plain hint.
        let e = apply_edit("  x\n  y\n x\n", "y", "z", false);
        assert!(e.is_ok(), "an exact match still wins");
        let e = apply_edit("  a\n  a\n", "\ta", "b", false).unwrap_err();
        assert!(e.contains("Line 1 has similar text"), "{e}");
    }

    fn ws(name: &str) -> Workspace {
        let d = std::env::temp_dir().join(format!("crimson-tools-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src/inner")).unwrap();
        std::fs::create_dir_all(d.join("target")).unwrap();
        std::fs::write(d.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(d.join("src/main.rs"), "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n").unwrap();
        std::fs::write(d.join("src/inner/lib.rs"), "pub fn helper() -> i32 {\n    1\n}\n").unwrap();
        std::fs::write(d.join("target/junk.rs"), "fn main() {}\n").unwrap();
        Workspace::new(Fence::new(&d).unwrap(), Platform::detect(), None)
    }

    async fn call(ws: &Workspace, name: &str, args: Value) -> Output {
        match prepare(name, &args.to_string(), ws) {
            Ok(p) => p.execute(ws, &CancellationToken::new()).await,
            Err(e) => Output::error(e),
        }
    }

    #[tokio::test]
    async fn reading_and_finding() {
        let w = ws("read");
        let o = call(&w, READ_FILE, json!({"path": "src/main.rs"})).await;
        assert!(o.content.starts_with("1│fn main() {\n2│    let x = 1;"), "{}", o.content);
        // A short file comes whole, even for a range.
        let o = call(&w, READ_FILE, json!({"path": "src/main.rs", "start_line": 2, "end_line": 3})).await;
        assert!(o.content.starts_with("1│fn main() {\n2│"), "{}", o.content);
        assert!(o.content.ends_with("4│}\n(the whole file: it is short)"), "{}", o.content);
        let long: String = (1..=200).map(|i| format!("line {i}\n")).collect();
        std::fs::write(w.root().join("long.txt"), long).unwrap();
        let o = call(&w, READ_FILE, json!({"path": "long.txt", "start_line": 2, "end_line": 3})).await;
        assert!(o.content.starts_with("2│line 2\n3│line 3\n"), "{}", o.content);
        assert!(o.content.contains("lines 2–3 of 200; read more with start_line 4"), "{}", o.content);

        let o = call(&w, LIST_FILES, json!({})).await;
        assert!(o.content.contains("src/inner/") && !o.content.contains("target"), "{}", o.content);
        let o = call(&w, GLOB, json!({"pattern": "*.rs"})).await;
        assert_eq!(o.content, "src/inner/lib.rs\nsrc/main.rs");
        let o = call(&w, GREP, json!({"pattern": "fn \\w+", "glob": "*.rs"})).await;
        assert_eq!(o.content, "src/inner/lib.rs:1: pub fn helper() -> i32 {\nsrc/main.rs:1: fn main() {");
        let o = call(&w, READ_FILE, json!({"path": "../etc/passwd"})).await;
        assert!(o.error && o.content.contains("outside the project folder"), "{}", o.content);
    }

    #[test]
    fn docstring_quotes_written_as_one_are_restored() {
        let text = "\"\"\"Small helpers.\"\"\"\n\n\ndef f(x):\n    \"\"\"Doubles x.\"\"\"\n    return 2 * x\n";
        // The model's copy, with each closing """ written as ".
        let old = "def f(x):\n    \"\"\"Doubles x.\"\n    return 2 * x\n";
        let new = "def f(x):\n    \"\"\"Doubles x.\"\n    return 2 * x\n\n\ndef g(x):\n    \"\"\"Triples x.\"\n    return 3 * x\n";
        let after = apply_edit(text, old, new, false).unwrap();
        assert_eq!(
            after,
            "\"\"\"Small helpers.\"\"\"\n\n\ndef f(x):\n    \"\"\"Doubles x.\"\"\"\n    return 2 * x\n\n\ndef g(x):\n    \"\"\"Triples x.\"\"\"\n    return 3 * x\n"
        );
        // Lines that are valid as written are left alone.
        let ok = "    \"\"\"First line of a longer doc,\n    \"\"\"Say \"hi\"\n    \"\"\"Done.\"\"\"\n";
        assert_eq!(docstring_quotes(ok), ok);
        assert_eq!(docstring_quotes("    \"\"\"Done.\"\n"), "    \"\"\"Done.\"\"\"\n");
        // A quote that is really one quote still matches as one.
        let t2 = "x = \"a\"\n\"\"\"doc\"\"\"\n";
        assert_eq!(apply_edit(t2, "x = \"a\"", "x = \"b\"", false).unwrap(), "x = \"b\"\n\"\"\"doc\"\"\"\n");
    }

    #[tokio::test]
    async fn an_edit_that_repeats_the_file_is_refused() {
        let w = ws("repeat");
        let file = "def title_case(text):\n    return text.title()\n\n\ndef truncate(text, n):\n    return text[:n]\n";
        std::fs::write(w.root().join("s.py"), file).unwrap();
        // The whole file again in new_text, but only a short line in old_text.
        let args = json!({"path": "s.py", "old_text": "    return text[:n]\n",
            "new_text": format!("{file}\n\ndef slugify(text):\n    return text.lower()\n")});
        let Err(e) = prepare(EDIT, &args.to_string(), &w) else { panic!("not refused") };
        assert!(e.contains("repeats lines that are already in the file outside old_text (line 1 on)"), "{e}");
        // Sent again, it is still refused.
        assert!(prepare(EDIT, &args.to_string(), &w).is_err());
        // Replacing the whole file is not a repeat; nor is adding after a function.
        let whole = json!({"path": "s.py", "old_text": file, "new_text": format!("import re\n\n{file}")});
        assert!(prepare(EDIT, &whole.to_string(), &w).is_ok());
        let after = json!({"path": "s.py", "old_text": "    return text[:n]\n",
            "new_text": "    return text[:n]\n\n\ndef slugify(text):\n    return text.lower()\n"});
        assert!(prepare(EDIT, &after.to_string(), &w).is_ok());
        // A new test that shares its setup lines with the one before it is not a repeat.
        let tests = "class T:\n    def test_a(self):\n        db = connect()\n        db.reset()\n        user = db.add_user(\"ann\")\n        token = login(user)\n        assert token\n";
        std::fs::write(w.root().join("t.py"), tests).unwrap();
        let add = json!({"path": "t.py", "old_text": "        assert token\n", "new_text": "        assert token\n\n    def test_b(self):\n        db = connect()\n        db.reset()\n        user = db.add_user(\"ann\")\n        token = login(user)\n        assert token.valid\n"});
        assert!(prepare(EDIT, &add.to_string(), &w).is_ok());
    }

    #[tokio::test]
    async fn editing() {
        let w = ws("edit");
        let p = prepare(
            EDIT,
            &json!({"path": "src/main.rs", "old_text": "let x = 1;", "new_text": "let x = 2;"}).to_string(),
            &w,
        )
        .unwrap();
        let Effect::Change(c) = &p.effect else { panic!() };
        assert_eq!(c.counts(), (1, 1));
        assert!(c.diff().contains("-    let x = 1;\n+    let x = 2;"), "{}", c.diff());
        let o = p.execute(&w, &CancellationToken::new()).await;
        assert!(!o.error, "{}", o.content);
        assert!(std::fs::read_to_string(w.root().join("src/main.rs")).unwrap().contains("let x = 2;"));

        // Indentation wrong in different ways: the error quotes the lines to copy.
        let o = call(
            &w,
            EDIT,
            json!({"path": "src/main.rs", "old_text": "let x = 2;\n        println!(\"{x}\");", "new_text": "y"}),
        )
        .await;
        assert!(o.error && o.content.contains("Ignoring indentation it matches these lines"), "{}", o.content);
        // Line numbers copied from read_file are tolerated.
        let o = call(
            &w,
            EDIT,
            json!({"path": "src/main.rs", "old_text": "2│    let x = 2;", "new_text": "2│    let x = 3;"}),
        )
        .await;
        assert!(!o.error, "{}", o.content);
        assert!(std::fs::read_to_string(w.root().join("src/main.rs")).unwrap().contains("    let x = 3;\n"));
        // Twice: asks for more context.
        std::fs::write(w.root().join("src/dup.rs"), "a\na\n").unwrap();
        let o = call(&w, EDIT, json!({"path": "src/dup.rs", "old_text": "a", "new_text": "b"})).await;
        assert!(o.content.contains("occurs 2 times"), "{}", o.content);
        let o =
            call(&w, EDIT, json!({"path": "src/dup.rs", "old_text": "a", "new_text": "b", "replace_all": true})).await;
        assert!(!o.error);
        assert_eq!(std::fs::read_to_string(w.root().join("src/dup.rs")).unwrap(), "b\nb\n");

        // A file changed between prepare and execute is not overwritten.
        let p =
            prepare(EDIT, &json!({"path": "src/dup.rs", "old_text": "b\nb", "new_text": "c"}).to_string(), &w).unwrap();
        std::fs::write(w.root().join("src/dup.rs"), "someone else\n").unwrap();
        let o = p.execute(&w, &CancellationToken::new()).await;
        assert!(o.error && o.content.contains("changed since it was read"), "{}", o.content);
    }

    #[tokio::test]
    async fn writing_and_line_endings() {
        let w = ws("write");
        let o = call(&w, WRITE_FILE, json!({"path": "docs/new.md", "content": "# Hi\n"})).await;
        assert!(o.summary.starts_with("created docs/new.md (+1 −0)"), "{}", o.summary);
        std::fs::write(w.root().join("win.txt"), "one\r\ntwo\r\n").unwrap();
        call(&w, EDIT, json!({"path": "win.txt", "old_text": "one\ntwo", "new_text": "uno\ndos"})).await;
        assert_eq!(std::fs::read_to_string(w.root().join("win.txt")).unwrap(), "uno\r\ndos\r\n");
        assert_eq!(removed_definitions("def a():\n    pass\n\nclass B:\n    pass\n", "class B:\n    pass\n"), ["a"]);
        assert!(removed_definitions("pub fn x() {}\n", "pub fn x() {}\nfn y() {}\n").is_empty());
        // An existing file is replaced only once it has been read.
        std::fs::write(w.root().join("old.txt"), "keep me\n").unwrap();
        let o = call(&w, WRITE_FILE, json!({"path": "old.txt", "content": "new\n"})).await;
        assert!(o.error && o.content.contains("you have not read it"), "{}", o.content);
        call(&w, READ_FILE, json!({"path": "old.txt"})).await;
        let o = call(&w, WRITE_FILE, json!({"path": "old.txt", "content": "new\n"})).await;
        assert!(!o.error, "{}", o.content);
    }

    #[tokio::test]
    async fn commands_run_in_the_project() {
        let w = ws("cmd");
        let cmd = if cfg!(windows) { "Get-ChildItem -Name src" } else { "ls src" };
        let o = call(&w, RUN_COMMAND, json!({"command": cmd})).await;
        assert!(o.content.starts_with("exit code 0") && o.content.contains("main.rs"), "{}", o.content);
    }

    #[test]
    fn bad_arguments_say_what_to_do() {
        let w = ws("args");
        assert!(prepare(READ_FILE, "{not json", &w).unwrap_err().contains("not valid JSON"));
        assert!(prepare(READ_FILE, "{}", &w).unwrap_err().contains("missing argument `path`"));
        assert!(prepare("delete_everything", "{}", &w).unwrap_err().contains("no tool named"));
        assert!(prepare(GREP, r#"{"pattern":"("}"#, &w).unwrap_err().contains("not a valid regular expression"));
    }
}

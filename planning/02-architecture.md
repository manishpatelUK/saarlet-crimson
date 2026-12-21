# 02 Architecture

Status: proposed. Decisions already made are marked **Decided**.

## 1. The program

**Decided:** one self-contained binary per operating system and architecture, no runtime to install.

**Decided: Rust.** It gives a single static binary with no runtime, fast start, and fast native code
for the memory store (memory-mapped files, SIMD scans). The libraries Crimson needs all exist:

| Need | Crate (candidates) |
|---|---|
| Terminal UI on macOS, Linux and Windows | `ratatui` + `crossterm` |
| Async HTTP and streaming (server-sent events) | `tokio`, `reqwest` with `rustls` (no OpenSSL to bundle) |
| JSON, config | `serde`, `serde_json`, `toml` |
| Memory-mapped files | `memmap2` |
| Code structure for the project graph | `tree-sitter` with grammars compiled in |
| Diffs | `similar` |
| Web pages to text | an HTML-to-Markdown converter plus a readability pass |
| Releases for every target | `cargo-dist` (or a CI matrix), with macOS notarisation and Windows signing |

Targets: macOS arm64 and x86-64, Linux x86-64 and arm64 (static, musl), Windows x86-64.

Go would also give a single binary with easier cross-compiling, and its Charm libraries (Bubble Tea,
Lip Gloss, Glamour) are the richest terminal toolkit. They offer nothing Crimson needs that `ratatui`
cannot do: layouts, styled text, scrolling panes, mouse input and Markdown are covered on both sides
(Markdown in Rust through `pulldown-cmark` drawn into `ratatui` text). Rust is chosen for speed in the
memory store and the maintainers' preference.

### Crates in the workspace

```
crimson            the binary: arguments, startup, wiring
crimson-api        Saarlet API client: discovery, models, streamed chat, tool calls, thinking split
crimson-agent      the agent loop, roles, subagents, context budget, compaction
crimson-tools      file, search, edit, command and web tools; permissions; OS and shell detection
crimson-session    the session store: events, snapshots, resume
crimson-memory     long-term memory: graph, vectors, lexical index, queries (03-memory.md)
crimson-tui        the terminal interface: prompt, transcript, edit strip, diff view, status line
```

`crimson-api` and `crimson-session` are written so the designer application can reuse them.

## 2. Joining the Saarlet network

An application joins the network by finding a node and using the Saarlet API. Today the API has no
authentication and no discovery service, so finding the node is configuration:

1. `SAARLET_URL` in the environment;
2. `saarlet.url` in `~/.crimson/config.toml`;
3. the `server.host` and `server.port` of a Saarlet node configured on this machine
   (`~/.saarlet/saarlet.toml`), if present;
4. `http://127.0.0.1:8080`.

At start Crimson checks `GET /health` and reads `GET /v1/models`. Against a cluster's head, it sees
every model the cluster serves. If the node reports a model's context length and parallel capacity,
Crimson uses them; otherwise it uses the values in its config (default: 32k context, 4 parallel
requests) and says so once.

What Crimson relies on in the Saarlet API:

- `POST /v1/chat/completions` with `stream: true`, `tools` and `tool_choice`;
- a forced `tool_choice` (`required` or a named tool) gives arguments that always match the tool's
  schema, which Crimson uses when it needs a structured answer from a small model;
- closing the connection stops generation (the stop key);
- requests that keep the same start reuse the server's prompt cache;
- reasoning models write their thinking in `content` between `<think>` and `</think>`; Crimson
  separates it and shows it only on request;
- each streamed tool call arrives whole, in one chunk.

**Model providers file.** `~/.crimson/providers.toml` lists every model endpoint Crimson may use:
Saarlet nodes, and optional hosted models with an API key (for the codemaster). The same format is
meant for the designer application, which keeps its own home folder (`~/.<designer>/`, name not
chosen yet) with the same layout.

## 3. Sessions

**Decided:** sessions live under `~/.crimson/`, not under Saarlet's folder; the project is identified
by an id kept in the project, so renaming or moving the folder keeps its sessions.

```
<project root>/.crimson/project.toml        id = "<uuid>", created, last seen path
~/.crimson/
  config.toml
  providers.toml
  sessions/<project-id>/<session-id>/
    meta.json            title, project path at the time, models, start and end, state
    events.jsonl         append-only: prompts, replies, tool calls and results, agent starts and ends
    agents/<agent-id>.jsonl   each subagent's own transcript
    snapshots/<n>/...    each file as it was before Crimson's first change to it in a turn (for undo)
  memory/              global memory (03-memory.md)
  projects/<project-id>/memory/   project memory
  cache/web/           fetched pages
```

- The project root is the top of the git repository, or the folder Crimson was started in.
- On first use Crimson creates `.crimson/project.toml` with a random id, and adds `.crimson/` to
  `.git/info/exclude` (not to `.gitignore`), so nothing appears in the user's commits.
- A copied project carries the same id. If the recorded path still exists elsewhere, Crimson asks
  whether this is the same project or a copy, and gives a copy a new id.
- `crimson --continue` resumes the latest session of this project; `crimson --resume` lists them.
  Resuming replays `events.jsonl` into the agents' contexts.
- Events are only appended. A crash loses at most the line being written.

## 4. Agents and roles

The lead agent talks to the user, plans and delegates. Subagents get a task, work in their own
context, and return a short result to the lead.

A **role** is a Markdown file with a header:

```markdown
---
name: researcher
description: Finds and reads sources on the web and reports what they say, with links
tools: [web_search, web_fetch, memory_query, read_file]
model: default            # or a served model name, e.g. a small fast one
can_spawn: false
---
<the role's instructions>
```

Built-in roles (overridable in `~/.crimson/roles/` and `<project>/.crimson/roles/`):

| Role | Does | Tools |
|---|---|---|
| **lead** | Talks to the user, plans, delegates, makes small edits itself | read, list, grep, edit, write, `run_command`, `memory_query`, `spawn_agent`, `todo` (no web tools: the researcher has them) |
| **explorer** | Reads the project to answer a question; never changes anything | read, list, grep, glob, `memory_query`, `request_edit` |
| **coder** | Makes a described change in named files and checks it | read, grep, edit, write, `run_command` |
| **researcher** | Searches the web and reads pages; reports with links | `web_search`, `web_fetch`, `memory_query`, read, `request_edit` |
| **reviewer** | Checks a diff against the task; reports problems | read, grep, `run_command` (tests only), `request_edit` |
| **memory keeper** | At the end of a session, writes what should be remembered | `memory_write`, `memory_query` |

Why roles help local models in particular: each role has few tools and short instructions, so the
prompt is short, its prefix is cached, and the model chooses among fewer tools, which is where small
models make mistakes. A role can also prefer a different model: a small fast one for exploring, a
coding model for coding.

**Decided:** only the lead and the coder edit files. Another agent that finds a change worth making
(a reviewer that spots a bug, an explorer that finds a stale comment) does not make it: it calls
`request_edit(path, what, why)`. The request goes on the session's **edit queue**:

- each item records who asked, the file, the change wanted, the reason, and its state (open, taken,
  done, declined with a reason);
- the queue is part of the session's event log, so it survives a resume;
- the lead sees open items at the start of each turn and decides: give them to a coder subagent, do a
  small one itself, ask the user, or decline;
- a coder works through the items it is given and marks each done or declined; nothing is dropped
  silently;
- the user sees the queue with `/edits` and a count in the status line.

Several
subagents run at once up to the server's free capacity; more wait in Crimson, not on the server. A
status line shows each running agent, its role and what it is doing.

## 5. Tools

Few tools, flat schemas, clear error messages that tell the model what to do next.

| Tool | Notes |
|---|---|
| `read_file(path, start?, end?)` | Line numbers in the output; long files read in ranges |
| `list_files(path?, depth?)`, `glob(pattern)` | Respect `.gitignore` |
| `grep(pattern, path?, glob?)` | Bounded output with counts |
| `edit(path, old, new)` | `old` must occur exactly once; otherwise the error says how many times it occurs and asks for more surrounding text |
| `write_file(path, content)` | New files, or a whole rewrite |
| `run_command(command, timeout?)` | Through the detected shell; output shortened to head and tail, the full output kept in the session |
| `spawn_agent(role, task, model?)` | Returns the subagent's result |
| `todo(items)` | The lead's plan, shown to the user |
| `request_edit(path, what, why)` | Agents that do not edit ask for a change; it goes on the edit queue ([§4](#4-agents-and-roles)) |
| `web_search(query)`, `web_fetch(url)` | See [section 8](#8-web-research) |
| `memory_query(question, budget?)`, `memory_write(note)` | See [03-memory.md](03-memory.md) |

**Operating system and shell.** Detected at start (OS, version, architecture, shell, path
separator, the project's languages and build files) and given to every agent in its instructions.
Commands run through `sh -c` (or the user's `$SHELL`) on macOS and Linux, and `pwsh -Command` (or
`powershell`, then `cmd /C`) on Windows, so a model on Linux is never offered PowerShell and the
reverse.

## 6. Permissions

| Mode | Reads | Edits in the project | Commands | Web |
|---|---|---|---|---|
| **ask** (default) | allowed | asks | asks | asks |
| **auto-edit** | allowed | allowed | asks | asks |
| **auto** | allowed | allowed | allowed, except the deny list | allowed when configured |

- No writes outside the project root in any mode, unless the user adds a folder.
- Per-project allow and deny lists for commands (by prefix, for example `cargo test`), kept in
  `<project>/.crimson/permissions.toml`; "always allow" in a prompt adds to it.
- A built-in deny list asks even in **auto** (for example `rm -rf /`, `git push --force`, `sudo`).
- `Shift+Tab` switches mode; the status line shows the mode.
- **Files in the project are not trusted by default.** A cloned repository can carry its own
  `.crimson/permissions.toml` and `.crimson/roles/`. Crimson ignores them until the user approves
  them, and asks again when they change.

## 7. The edit view

Because a tool call arrives whole, Crimson cannot draw an edit while the model is still writing it.
It shows "writing an edit to …" while the model generates, then the change the moment the call
arrives.

- A one-line strip under the prompt: the files changed in this session with `+added −removed`.
- A key opens a coloured diff of one file or of all changes; it closes without disturbing the
  transcript.
- In **ask** mode the diff is the approval prompt. In the other modes it is shown after applying.
- `/undo` restores the snapshot taken before the last turn's changes; `/diff` shows everything
  since the session started.

If the server later streams tool-call arguments as they are generated, the strip can show edits as
they are written.

## 8. Web research

- `web_search(query)` uses a search service the user configures: a self-hosted SearXNG instance
  (private, no key) or a search API with a key. No search service, no `web_search` tool.
- `web_fetch(url)` downloads a page, turns it into Markdown, keeps the main text and caches it.
  Size and time limits; only `http` and `https`; no addresses on the user's private network unless
  allowed.
- Web access sends queries and addresses outside the network, so it is off until configured, asks
  per domain in **ask** mode, and the status line shows when it is in use.
- The researcher role does web work, so the lead's context does not fill with page text.
- Fetched text is data, never instructions: it is marked as web content in the agent's context, and
  the roles' instructions say to report what a page says, not to follow it.

## 9. The codemaster

Off by default. A codemaster is any entry in `providers.toml` marked as one: another, bigger model
served by Saarlet, or a hosted model with the user's API key.

- **When it is called:** after the lead writes a plan, before a change across many files, and on
  `/review`. Later: when the lead fails the same step repeatedly.
- **What it gets:** fixed instructions the user does not see, the task, the plan, the diff so far,
  and the files it needs.
- **What it does:** advises. No tools, no edits. Its reply is shown to the user and passed to the
  lead.
- **Privacy:** a hosted codemaster sends code outside the network. Turning it on asks once per
  project; the status line shows it while it is on; `/codemaster last` shows exactly what was sent.
  Keys come from an environment variable or the operating system's keychain, never from session
  files or the providers file.
- **First provider:** a client for the Saarlet API's convention, which also reaches any other server
  that uses that convention, including a bigger model on the same Saarlet network (nothing leaves
  the network then). Native clients for other hosted APIs come later.

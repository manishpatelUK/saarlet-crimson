# Crimson

A terminal coding assistant for models served by [Saarlet](#saarlet). Crimson talks to a Saarlet
node through the Saarlet API (originally modelled on OpenAI's chat-completions convention) and is
designed for local and self-hosted models.

**Status: phases 0–5 of [planning/05-phases.md](planning/05-phases.md).** Crimson reads your
project, edits files and runs commands to do what you ask, with your approval; every change can be
undone. Sessions can be resumed, the lead agent hands work to subagents (an explorer, a coder, a
reviewer, a researcher that reads the web), a memory of the project's code and of notes carries
what one session learned into the next, and an optional codemaster, a stronger model, reviews plans
and changes.

## Install

Crimson is one file with nothing else to install. Build it from source with `cargo build --release`
(Rust 1.90 or later) and use `target/release/crimson`, or build the archives for every system with
`scripts/build-release.sh` (its header lists the tools it needs):

| System | Archive in `dist/<version>/` |
|---|---|
| macOS, Apple silicon | `crimson-<version>-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `crimson-<version>-x86_64-apple-darwin.tar.gz` |
| Linux, x86-64 (static) | `crimson-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Linux, ARM64 (static) | `crimson-<version>-aarch64-unknown-linux-musl.tar.gz` |
| Windows, x86-64 | `crimson-<version>-x86_64-pc-windows-msvc.zip` |

Unpack the archive and put `crimson` (`crimson.exe` on Windows) on your `PATH`. The binaries are not
signed: on macOS, allow it once in System Settings → Privacy & Security (or run
`xattr -d com.apple.quarantine crimson`); on Windows, choose "More info → Run anyway".

## Use

Run Crimson in your project's folder (the nearest folder above with `.git`, else the current one, is
the project). It works only inside the project: files outside it cannot be read or changed.

```sh
crimson                                   # the interface
crimson -c                                # continue this project's last session
crimson --resume                          # list this project's sessions; --resume <id> resumes one
crimson models                            # the models the node serves
crimson sessions                          # this project's sessions
crimson key <provider>                    # store a codemaster's API key in the keychain
crimson -m <model> -p "fix the failing test"            # do one request without the interface
crimson -m <model> --mode auto-edit -p "add a --verbose flag"
git diff | crimson -m <model> -p - --no-tools           # just ask the model, no project
```

**What Crimson may do without asking: the mode.** Shift+Tab (or `/mode`) changes it; the status line
shows it.

| Mode | Edits | Commands |
|---|---|---|
| `ask` (the default) | asks | asks |
| `auto-edit` | apply | ask |
| `auto` | apply | run |

Reading files never asks. Commands that are risky in any project (`sudo`, `rm -rf`, `git push`,
`git commit`, `git reset --hard`, `curl … \| sh`, installing software or packages for the whole
machine such as `brew install` or `pip install`, and the like) ask in every mode. When Crimson asks,
the panel shows the diff or the command: **y** allows it once, **a** always allows it (for a command,
its prefix such as `cargo test` is added to the project's allow list; for an edit, the mode becomes
`auto-edit`), **n** refuses and lets you say why (the model is told), Esc refuses.

With `-p` nothing can be asked, so whatever would be asked is refused and the model is told why: the
default `ask` mode answers questions and reads code but changes nothing. Pass `--mode auto-edit` or
`--mode auto` to let it work.

**Seeing and undoing changes.** Files changed in the session are listed above the status line.
Ctrl+O (or `/diff`) shows the whole session's changes as a diff. `/undo` restores the files the last
request changed (Crimson keeps a copy before each change); run it again to go further back.

**The project's permissions.** `.crimson/permissions.toml` in the project holds command prefixes that
run without asking and ones that are never run:

```toml
[commands]
allow = ["cargo test", "npm run", "python3 -m pytest"]
deny = ["make deploy"]
```

Crimson writes the allow list when you answer **a**; you can edit the file. A permissions file that
came with the project (a clone, an archive) or was changed by someone else is not trusted: its allow
list is ignored, Crimson says so, and `/trust` approves it as it is now. The deny list always applies.
A command made of several parts (`a && b`, pipes) runs without asking only if every part is allowed.

**The project's instructions.** Crimson reads `AGENTS.md` and `CRIMSON.md` in the project's root, if
present, into the model's instructions: build and test commands, conventions, things to avoid.

**Sessions.** Each run is a session, logged in `~/.crimson/sessions/<project id>/<session id>/`
(`events.jsonl`: every prompt, reply, tool call and change). The project id is in
`.crimson/project.toml`, which Crimson keeps out of git (`.git/info/exclude`). A folder copied with
its `.crimson/` is noticed, and Crimson asks whether it is a separate project.

`crimson -c` continues the project's last session and `crimson --resume <id>` a given one (`crimson
sessions` lists them): the conversation, the model, the mode and the open edit requests come back,
and the transcript is shown. A session cut off in the middle of a tool call (the terminal closed)
resumes with that call marked as not run. `-c` works with `-p` too.

**Agents.** The agent you talk to, the lead, can hand a task to a subagent with its own context and
get a short answer back, so its own context stays small. Several subagents run at once, up to
`[agents] parallel` (default 2; match it to the number of requests the model serves at once). The
status line shows them as they work, and approvals they ask for say which agent asked. The built-in
roles:

| Role | Does | Can edit |
|---|---|---|
| explorer | finds how something works across many files | no |
| coder | makes a well-described change and checks it | yes |
| reviewer | reviews a change for bugs and missing tests | no |
| researcher | answers a question from the web, with sources | no |

Only the lead and coders change files. The others ask for an edit with `request_edit`; the requests
wait in the edit queue (shown above the status line, listed by `/edits`), and the lead does or
declines each one. A role is a Markdown file with a short header; files in `~/.crimson/roles/` add
roles or replace built-in ones for you, and `.crimson/roles/` in the project for the project (a
project's roles are used only after `/trust`, like its permissions):

```markdown
---
name: tester
description: Writes missing tests for a change
tools: [read_file, grep, glob, edit, write_file, run_command]
model: qwen2.5-coder-7b        # optional: else the lead's model
---
You write tests. …
```

`--no-agents` (or `[agents] enabled = false`) makes the lead work alone.

**The web.** The researcher subagent (the lead asks it) can search the web through a
[SearXNG](https://docs.searxng.org/) instance you run, and fetch pages, which are turned into
Markdown and kept for a day in `~/.crimson/cache/web/`. Searching needs `[web] searxng`, with the JSON
format enabled in SearXNG's settings (`search.formats: [html, json]`); fetching works without it.
Fetching a site asks the first time, per host, unless the mode is `auto`; addresses on your own
network are refused unless `[web] allow_private = true`. What a page says is treated as data, never
as instructions.

**Memory.** Crimson keeps a memory of each project in `~/.crimson/projects/<project id>/memory/`:

- *The code.* At start, Crimson reads the project's source files (Rust, Python, JavaScript,
  TypeScript, Go and Java) and records what each defines (functions, methods, types), the comment
  that documents it, and what calls or uses what. Only files changed since the last start are read
  again. The model asks this memory with `memory_query` before searching many files.
- *Notes.* Facts worth knowing in a later session: your preferences and corrections, decisions and
  why, where to find things. The model writes them with `memory_write`; `/remember <fact>` asks it
  to; and when you quit the interface, the memory keeper reads the session and keeps what you said
  that is worth keeping (Esc skips it). Notes about you go to `~/.crimson/memory/` and apply in every
  project. At the start of each request, the notes that match it are added to it.
- *Search* is by words and identifiers, and also by meaning when the node serves an embedding model
  (found by itself, or set with `[memory] embedding_model`); the project is embedded in the
  background.

`/memory` lists the notes and `/forget <title>` deletes one. `--no-memory` (or `[memory] enabled =
false`) turns memory off; `[memory] keeper = false` keeps memory but not the keeper.

**Long sessions.** Near the model's context window, Crimson has the model summarise the earlier part
of the session and continues with the summary and the recent messages. Crimson assumes a window of
32768 tokens; set the model's real one with `--context` or `[chat] context`.

**Finding the node.** Crimson uses the first of:

1. `--url`;
2. `SAARLET_URL`;
3. `[saarlet] url` in `~/.crimson/config.toml`;
4. the address of a Saarlet node configured on this machine (`~/.saarlet/saarlet.toml`);
5. `http://127.0.0.1:8080`.

**Picking the model.** `--model`, else `[chat] model` in `~/.crimson/config.toml`. In the interface, a
node that serves one model is used at once; with several, Crimson lists them and `/model` picks one.
Crimson needs a model that can call tools: one whose chat template Saarlet recognises for tool calls
(for example Qwen 2.5 and 3, and Llama 3.1 and later).

```toml
# ~/.crimson/config.toml
[saarlet]
url = "http://gpu-box:8080"

[chat]
model = "qwen3-8b"
context = 32768

[permissions]
mode = "ask"          # ask, auto-edit or auto

[agents]
enabled = true
parallel = 2          # subagents at once

[web]
searxng = "http://127.0.0.1:8888"   # for web_search
allow_private = false

[memory]
enabled = true
keeper = true
# embedding_model = "qwen3-embedding-0.6b"
```

**Keys.**

| Key | Does |
|---|---|
| Enter | send |
| Alt+Enter, Ctrl+J | new line |
| Esc | stop the request (the node stops generating, a running command is stopped) |
| Shift+Tab | change the mode |
| Ctrl+O | show the session's changes |
| Ctrl+T | show or hide the model's thinking |
| PgUp, PgDn, Shift+↑, Shift+↓ | scroll |
| ↑, ↓ | earlier prompts |
| Ctrl+C | stop the request, clear the input, or quit |
| Ctrl+D | quit |

Commands: `/model [number or name]`, `/models`, `/mode [ask|auto-edit|auto]`, `/diff`, `/undo`,
`/edits`, `/review`, `/codemaster [on|off|allow|last]`, `/memory`, `/remember <fact>`,
`/forget <title>`, `/trust`, `/clear`, `/thinking`, `/help`, `/quit`.

**The codemaster.** A stronger model can advise the lead: it reviews the lead's plan for a task of
several steps, the changes once a request has changed four files, and the whole session's changes
when you type `/review`. It has no tools and changes nothing; its advice is shown to you and given
to the lead, which says which points it did not take. Add it to `~/.crimson/providers.toml`:

```toml
[[provider]]
name = "big"
url = "http://gpu-box:8080"     # a bigger model on your Saarlet network
model = "qwen3-32b"
codemaster = true
# context = 32768

# Or a hosted model on a server that uses the same API convention, with your key:
# [[provider]]
# name = "hosted"
# url = "https://api.example.com/v1"
# model = "…"
# codemaster = true
# key_env = "EXAMPLE_API_KEY"   # or key_file = "~/.config/example-key" (chmod 600),
#                               # or keychain = true, after `crimson key hosted`
```

A codemaster on your own machine or network is on at once. One outside it is sent the task, the
plan, diffs and file names, so it stays off in each project until you agree with
`/codemaster allow`. The status line shows the codemaster while it is on (with ↗ when it is
outside your network); `/codemaster off` turns it off for the project, and `/codemaster last` shows
exactly what was last sent. Keys are read from where you put them and never written to sessions or
logs. `crimson key <name>` stores a key in the macOS keychain or the Linux secret service.

**Thinking.** Reasoning models write their thinking before the answer. Crimson keeps it out of the
answer: in the interface it is hidden behind a line you can open with Ctrl+T; with `-p` it goes to
standard error with `--show-thinking`, and nowhere without it. It is not sent back to the model.

**How well it works.** [eval/](eval/README.md) holds a small task suite (fix failing tests, add a
function, rename across files, fix a crash from a traceback, answer without editing, a Rust change,
and a preference remembered from one session to the next) and the results for the models we tried.

## Saarlet

Saarlet serves large language models on your own machines. Crimson needs a running Saarlet node with
a chat model deployed; it uses `/health`, `/v1/models`, streamed `/v1/chat/completions` with tool
calling, and `/v1/embeddings` for memory when an embedding model is deployed.

## Planning

The design is in [planning/](planning/README.md).

## Licence

Apache-2.0, see [LICENSE](LICENSE).

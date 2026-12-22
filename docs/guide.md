# Using Crimson

Crimson works in a project: the nearest folder above the current one that has `.git`, else the
current folder. It reads, changes and runs things only inside it.

- [Starting](#starting)
- [Modes and approvals](#modes-and-approvals)
- [Seeing and undoing changes](#seeing-and-undoing-changes)
- [Sessions](#sessions)
- [Agents](#agents)
- [The web](#the-web)
- [Memory](#memory)
- [The codemaster](#the-codemaster)
- [Thinking](#thinking)
- [Keys and commands](#keys-and-commands)

Settings and the files Crimson reads are described in [configuration.md](configuration.md).

## Starting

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

Other flags: `--url` (the node), `--context` (the model's context window), `--no-agents`,
`--no-memory`, `--show-thinking` (with `-p`). `crimson --help` lists them all.

With `-p`, progress goes to standard error and the answer to standard output, so the answer can be
piped. Nothing can be asked with `-p`, so whatever would be asked is refused and the model is told
why: the default `ask` mode answers questions and reads code but changes nothing. Pass
`--mode auto-edit` or `--mode auto` to let it work.

## Modes and approvals

What Crimson may do without asking is set by the mode. Shift+Tab (or `/mode`) changes it; the status line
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

Commands you answer **a** to are kept in the project's permissions file, with commands that are
never run; see [configuration.md](configuration.md#the-projects-permissions).

## Seeing and undoing changes

Files changed in the session are listed above the status line.
Ctrl+O (or `/diff`) shows the whole session's changes as a diff. `/undo` restores the files the last
request changed (Crimson keeps a copy before each change); run it again to go further back.

## Sessions

Each run is a session, logged in `~/.crimson/sessions/<project id>/<session id>/`
(`events.jsonl`: every prompt, reply, tool call and change). The project id is in
`.crimson/project.toml`, which Crimson keeps out of git (`.git/info/exclude`). A folder copied with
its `.crimson/` is noticed, and Crimson asks whether it is a separate project.

`crimson -c` continues the project's last session and `crimson --resume <id>` a given one (`crimson
sessions` lists them): the conversation, the model, the mode and the open edit requests come back,
and the transcript is shown. A session cut off in the middle of a tool call (the terminal closed)
resumes with that call marked as unfinished, so the model checks before relying on it. `-c` works with `-p` too.

Near the model's context window, Crimson has the model summarise the earlier part
of the session and continues with the summary and the recent messages. Crimson assumes a window of
32768 tokens; set the model's real one with `--context` or `[chat] context`.

## Agents

The agent you talk to, the lead, can hand a task to a subagent with its own context and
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

## The web

Web access is off until you add a `[web]` section to `~/.crimson/config.toml` (an empty one is
enough to fetch pages). Then the researcher subagent (the lead asks it) can fetch pages, which are
turned into Markdown and kept for a day in `~/.crimson/cache/web/`, and search the web through a
[SearXNG](https://docs.searxng.org/) instance you run: set `[web] searxng` to its address, with the
JSON format enabled in SearXNG's settings (`search.formats: [html, json]`).
Fetching a site asks the first time, per host, unless the mode is `auto`; addresses on your own
network are refused unless `[web] allow_private = true`. What a page says is treated as data, never
as instructions.

## Memory

Crimson keeps a memory of each project in `~/.crimson/projects/<project id>/memory/`:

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

## The codemaster

A stronger model can advise the lead: it reviews the lead's plan for a task of
several steps, the changes once a request has changed four files, a check (tests, build) that still
fails when the lead tries to finish, and the whole session's changes when you type `/review`. It has no tools and changes nothing; its advice is shown to you and given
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
plan, diffs, file names and the output of a failing check, so it stays off in each project until you agree with
`/codemaster allow`. The status line shows the codemaster while it is on (with ↗ when it is
outside your network); `/codemaster off` turns it off for the project, and `/codemaster last` shows
exactly what was last sent. Keys are read from where you put them and never written to sessions or
logs. `crimson key <name>` stores a key in the macOS keychain or the Linux secret service.

## Thinking

Reasoning models write their thinking before the answer. Crimson keeps it out of the
answer: in the interface it is hidden behind a line you can open with Ctrl+T; with `-p` it goes to
standard error with `--show-thinking`, and nowhere without it. It is not sent back to the model.

## Keys and commands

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

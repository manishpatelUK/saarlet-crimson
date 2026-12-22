# 05 Phases (draft)

Aim: something that works on a real task as early as possible, then add capabilities one phase at a
time. Each phase ends with something a user can run, on all three operating systems.

## Phase 0: chat that ships

- Rust workspace, CI testing every target, a script that builds the binaries for every target.
- Find the node ([02 §2](02-architecture.md#2-joining-the-saarlet-network)), read the models, pick
  one.
- Terminal interface: prompt, streamed reply, thinking hidden behind a key, Esc stops the reply.

**Done when:** the binary chats with a Saarlet node.

**Status (2026-12-21): done** on macOS (Apple silicon) against a real node: streamed replies, hidden
thinking, Esc stops generation on the node, Markdown, one-shot `-p`. CI tests every target against a
fake node; `scripts/build-release.sh` builds all five archives from a Mac. Running the binaries on
Linux and Windows against a node is one of the cross-system checks done once, at the end of all
phases ([phase 6](#phase-6-release)).

## Phase 1: one agent that can code

- Tools: read, list, glob, grep, edit, write, run command; OS and shell detection.
- Permission modes, the project fence, the deny list.
- `.crimson/project.toml`; the session event log and file snapshots (written, not yet resumable); edit strip, diff view and
  `/undo`.
- Context budget: shortened tool output; compaction near the context limit.
- The quality task suite ([04 #8](04-open-questions.md)) and its first results.

**Done when:** with a local coding model, Crimson completes the task suite's simple tasks, and the
results are written down.

**Status (2026-12-22): done** on macOS against a real node: 13 of 14 runs of the suite pass with
qwen3-8b; the results are in [eval/](../eval/README.md). Running it showed what small models get
wrong, and Crimson now guards against each: claiming tests passed without running them, or after
they failed (sent back, once for each); giving up or installing packages when a tool is missing (a
hint, installs always ask, the project's test files and framework are named); edits with slipped
indentation (applied when the slip is consistent, else the real lines are quoted); a docstring's
closing `"""` written as `"` (read as meant); new_text that repeats the file (refused); repeating a
failing call (a hint, then the turn ends); overwriting a file it never read (refused); an edit that
deletes other definitions (named in the result); reading a short file from the middle (shown whole);
tool calls written as text with broken JSON (repaired when they read as a call, else sent back).

## Phase 2: sessions

- `--continue`, `--resume` (replaying the event log from phase 1),
  copied-project detection.

**Done when:** a session interrupted by closing the terminal resumes with its agents' context intact.

**Status (2026-12-22): done.** The lead's conversation is rebuilt from the event log, through
compactions; a call cut off mid-way is marked unfinished (it may have run in part); the model, the
mode and the open edit requests come back. Checked by killing Crimson during a running command and
continuing the session with `-c` (before the cut-off call's wording changed from "not run" to
unfinished; the wording is covered by a unit test, not re-run by hand). Subagents are not resumed: they are short-lived and report to the lead, whose
context holds their answers.

## Phase 3: roles, subagents, web research

- Role files and the built-in roles; `spawn_agent`; parallel subagents up to the server's capacity;
  the agents status line.
- `web_search` (SearXNG) and `web_fetch`; the researcher role; web permissions.
- `request_edit` and the edit queue: other agents ask, the lead or a coder edits; `/edits`.

**Done when:** the task suite runs no worse with roles than without, and a research question is
answered with sources by a researcher subagent, and a reviewer's requested fix reaches the edit
queue and is done or declined by the coder.

**Status (2026-12-22): done.** Checked by hand with qwen3-8b: a researcher subagent fetched a page
and answered with it as the source; a reviewer filed edit requests, coders did them and marked them
done. That check found two faults, now fixed: the same request filed twice, and a lead that said
the requests were done without marking them (it is now sent back to resolve them). On the suite the
lead never started a subagent (the tasks are small), so "no worse with roles" holds trivially: 9/14
with roles and 8/14 without on `c3d132d`. `web_search` needs a SearXNG instance; the check used
`web_fetch`, which works without one.

## Phase 4: memory

- Project graph from tree-sitter; the segment store; lexical index; `memory_query` with a budget.
- Notes, the memory keeper, automatic recall at turn start.
- Embeddings from the server when available.

**Done when:** a second session on a project uses what the first learned, measured on tasks that
need it.

**Status (2026-12-22): done.** The `remember` task gives an arbitrary rule in one session and checks
that the next session follows it: 0 of 3 runs passed with `--no-memory`; with memory 2 of 2 passed
with agents on, though the model does not always follow a recalled rule (1 of 2 in other setups). In the
interface, the keeper kept one correct note from a stated preference on quitting, and the next
session's related request recalled it. On a project of about 740 source files the first start,
indexing included, took about 7 s. Differences from the design are listed at the top of
[03-memory.md](03-memory.md).

## Phase 5: codemaster

- `providers.toml`, keys in the keychain, consent, the status indicator, `/codemaster last`.
- Plan review, `/review`, review before large changes.

**Done when:** a codemaster (a bigger Saarlet-served model, then a hosted one) reviews a plan and its
suggestion reaches the lead; the task suite shows whether it helps.

**Status (2026-12-22): built; not shown to help yet.** It reviews plans of three steps or more,
changes across four files, a check still failing when the lead tries to finish, and `/review`. A
Saarlet-served codemaster (the same qwen3-8b, not a bigger model) was checked by hand: its plan
review reached the lead, which carried on with the task. On the suite it was not consulted (the
tasks never trigger it), so whether it helps is still open. Not tried yet: a bigger Saarlet-served
model, and a hosted codemaster (it needs an account and key with a hosted provider that uses the
same API convention).

## Phase 6: release

- User documentation, install and update instructions, licence.
- Releases: `scripts/build-release.sh` builds the archives; publishing them is done by hand. No
  automated release pipeline (the repository is public). Signing and notarisation later, if wanted.
- The cross-system checks, all at once: the binaries from the script, run against a Saarlet node on
  macOS, Linux and Windows, through the task suite's tasks.

**Status (2026-12-22): ready to tag and publish.** The user documentation is in [docs/](../docs/).
The script builds all five archives on a Mac (its Linux branch, for GNU tar, has not been run). The
archives from it, built from `11fee94`, were checked on fresh machines:
Ubuntu 24.04 on x86_64 and on ARM64, and Windows Server 2022 (with Python installed as a user
would). On each, the binary fixed a failing test end to end against a Saarlet node (the Mac's, through
an SSH tunnel); macOS (Apple silicon) ran the whole suite. Not run on a machine: macOS on Intel (it
is built in CI, cross-compiled from Apple silicon without running its tests, and the binary was not
run). The checks found, and the
script now fixes: the builder's home folder in the binaries (Rust and C source paths; the script
fails if any is left), macOS metadata and owner names in the archives; and Crimson now spells
Python `python` on Windows. Still to do once published: download the archives from the release page
and run one on Linux and on Windows.

Phases 2 and 3 can run alongside each other. Memory (4) can start its storage work in parallel with
phase 1, since it depends only on the file format.

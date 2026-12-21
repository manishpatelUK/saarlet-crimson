# 05 Phases (draft)

Aim: something that works on a real task as early as possible, then add capabilities one phase at a
time. Each phase ends with something a user can run, on all three operating systems.

## Phase 0: chat that ships

- Rust workspace, CI building every target, a release that produces the binaries.
- Find the node ([02 §2](02-architecture.md#2-joining-the-saarlet-network)), read the models, pick
  one.
- Terminal interface: prompt, streamed reply, thinking hidden behind a key, Esc stops the reply.

**Done when:** the downloaded binary chats with a Saarlet node on macOS, Linux and Windows.

**Status (2026-12-21):** built. Chats with a real Saarlet node on macOS (Apple silicon): streamed
replies, hidden thinking, Esc stops generation on the node, Markdown, one-shot `-p`. CI builds and
tests every target against a fake node. Still to do for "done": run a downloaded release binary
against a node on Linux and Windows, which needs the first tagged release.

## Phase 1: one agent that can code

- Tools: read, list, glob, grep, edit, write, run command; OS and shell detection.
- Permission modes, the project fence, the deny list.
- `.crimson/project.toml`; the session event log and file snapshots (written, not yet resumable); edit strip, diff view and
  `/undo`.
- Context budget: shortened tool output; compaction near the context limit.
- The quality task suite ([04 #8](04-open-questions.md)) and its first results.

**Done when:** with a local coding model, Crimson completes the task suite's simple tasks, and the
results are written down.

## Phase 2: sessions

- `--continue`, `--resume` (replaying the event log from phase 1),
  copied-project detection.

**Done when:** a session interrupted by closing the terminal resumes with its agents' context intact.

## Phase 3: roles, subagents, web research

- Role files and the built-in roles; `spawn_agent`; parallel subagents up to the server's capacity;
  the agents status line.
- `web_search` (SearXNG) and `web_fetch`; the researcher role; web permissions.
- `request_edit` and the edit queue: other agents ask, the lead or a coder edits; `/edits`.

**Done when:** the task suite runs no worse with roles than without, and a research question is
answered with sources by a researcher subagent, and a reviewer's requested fix reaches the edit
queue and is done or declined by the coder.

## Phase 4: memory

- Project graph from tree-sitter; the segment store; lexical index; `memory_query` with a budget.
- Notes, the memory keeper, automatic recall at turn start.
- Embeddings from the server when available.

**Done when:** a second session on a project uses what the first learned, measured on tasks that
need it.

## Phase 5: codemaster

- `providers.toml`, keys in the keychain, consent, the status indicator, `/codemaster last`.
- Plan review, `/review`, review before large changes.

**Done when:** a codemaster (a bigger Saarlet-served model, then a hosted one) reviews a plan and its
suggestion reaches the lead; the task suite shows whether it helps.

## Phase 6: release

- Signed and notarised binaries, website download, install and update instructions, user
  documentation, licence, first public release.

Phases 2 and 3 can run alongside each other. Memory (4) can start its storage work in parallel with
phase 1, since it depends only on the file format.

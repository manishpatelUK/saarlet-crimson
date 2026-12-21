# Crimson

A terminal coding assistant for models served by [Saarlet](#saarlet). Crimson talks to a Saarlet
node through the Saarlet API (originally modelled on OpenAI's chat-completions convention) and is
designed for local and self-hosted models.

**Status: phase 0, a chat that ships.** It chats with any model a Saarlet node serves, in the
terminal or in scripts. Coding tools, sessions, subagents, memory and the codemaster come in later
phases ([planning/05-phases.md](planning/05-phases.md)).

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

```sh
crimson                          # the chat
crimson models                   # the models the node serves
crimson -m <model> -p "question" # ask once; the answer goes to standard output
git diff | crimson -m <model> -p - --show-thinking
```

**Finding the node.** Crimson uses the first of:

1. `--url`;
2. `SAARLET_URL`;
3. `[saarlet] url` in `~/.crimson/config.toml`;
4. the address of a Saarlet node configured on this machine (`~/.saarlet/saarlet.toml`);
5. `http://127.0.0.1:8080`.

**Picking the model.** `--model`, else `[chat] model` in `~/.crimson/config.toml`. In the chat, a node
that serves one model is used at once; with several, Crimson lists them and `/model` picks one.

```toml
# ~/.crimson/config.toml
[saarlet]
url = "http://gpu-box:8080"

[chat]
model = "qwen3-8b"
```

**Keys in the chat.**

| Key | Does |
|---|---|
| Enter | send |
| Alt+Enter, Ctrl+J | new line |
| Esc | stop the reply (the node stops generating at once) |
| Ctrl+T | show or hide the model's thinking |
| PgUp, PgDn, Shift+↑, Shift+↓ | scroll |
| ↑, ↓ | earlier prompts |
| Ctrl+C | stop the reply, clear the input, or quit |
| Ctrl+D | quit |

Commands: `/model [number or name]`, `/models`, `/clear`, `/thinking`, `/help`, `/quit`.

**Thinking.** Reasoning models write their thinking before the answer. Crimson keeps it out of the
answer: in the chat it is hidden behind a line you can open with Ctrl+T; with `-p` it goes to standard
error with `--show-thinking`, and nowhere without it. Earlier answers go back to the model without
their thinking.

## Saarlet

Saarlet serves large language models on your own machines. Crimson needs a running Saarlet node with
a chat model deployed; it uses `/health`, `/v1/models` and streamed `/v1/chat/completions`.

## Planning

The design is in [planning/](planning/README.md).

## Licence

Apache-2.0, see [LICENSE](LICENSE).

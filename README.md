# Crimson

A terminal coding assistant for models served by [Saarlet](#saarlet). Crimson talks to a Saarlet
node through the Saarlet API (originally modelled on OpenAI's chat-completions convention) and is
designed for local and self-hosted models.

Crimson reads your project, edits files and runs commands to do what you ask, with your approval,
and every change can be undone. The agent you talk to can hand work to subagents (an explorer, a
coder, a reviewer, a researcher that reads the web); a memory of the project's code and of notes
carries what one session learned into the next; and an optional codemaster, a stronger model,
reviews plans and changes. Nothing leaves your network unless you turn it on.

## Install

Crimson is one file. Download the archive for your system from the releases, check it, unpack it
and put `crimson` on your `PATH`; or build it with `cargo build --release`. Details, updating and
uninstalling: [docs/install.md](docs/install.md).

## Start

In your project's folder, with a Saarlet node running on this machine:

```sh
crimson                                   # the interface
crimson -m qwen3-8b -p "why does test_parse fail?"     # one request, answer on standard output
crimson -c                                # continue the last session
```

Crimson asks before it changes a file or runs a command; Shift+Tab switches to letting it edit, or
edit and run, without asking. `/help` lists the commands, `/undo` takes back the last request's
changes, Ctrl+O shows them all.

Crimson finds the node through `--url`, `SAARLET_URL`, `~/.crimson/config.toml`, or a Saarlet node
configured on the same machine. It needs a model that can call tools (for example Qwen 2.5 and 3, or
Llama 3.1 and later).

## Documentation

- [docs/guide.md](docs/guide.md): modes and approvals, undo, sessions, agents and roles, the web,
  memory, the codemaster, keys and commands.
- [docs/configuration.md](docs/configuration.md): `config.toml`, the project's permissions and
  instructions (`AGENTS.md`), roles, `providers.toml`, and where Crimson keeps things.
- [docs/install.md](docs/install.md): installing, updating, uninstalling.
- [eval/](eval/README.md): the task suite that measures how well Crimson works with a model, and
  the results for the models we tried.

## Saarlet

Saarlet serves large language models on your own machines. Crimson needs a running Saarlet node with
a chat model deployed; it uses `/health`, `/v1/models`, streamed `/v1/chat/completions` with tool
calling, and `/v1/embeddings` for memory when an embedding model is deployed.

## Planning

The design and the phase plan are in [planning/](planning/README.md).

## Licence

Apache-2.0, see [LICENSE](LICENSE).

# Configuration

Crimson works without configuration when a Saarlet node runs on the same machine. Everything below
is optional.

- [Finding the node](#finding-the-node)
- [Picking the model](#picking-the-model)
- [config.toml](#configtoml)
- [The project's permissions](#the-projects-permissions)
- [The project's instructions](#the-projects-instructions)
- [Roles](#roles)
- [providers.toml](#providerstoml)
- [Where Crimson keeps things](#where-crimson-keeps-things)

## Finding the node

Crimson uses the first of:

1. `--url`;
2. `SAARLET_URL`;
3. `[saarlet] url` in `~/.crimson/config.toml`;
4. the address of a Saarlet node configured on this machine (`~/.saarlet/saarlet.toml`);
5. `http://127.0.0.1:8080`.

## Picking the model

`--model`, else `[chat] model` in `~/.crimson/config.toml`. In the interface, a node that serves one
model is used at once; with several, Crimson lists them and `/model` picks one. Crimson needs a
model that can call tools: one whose chat template Saarlet recognises for tool calls (for example
Qwen 2.5 and 3, and Llama 3.1 and later). The [task suite's results](../eval/README.md#results) show
how well the models we tried work.

## config.toml

`~/.crimson/config.toml` (on Windows, `%USERPROFILE%\.crimson\config.toml`). Every key is optional;
the values shown are the defaults where there is one. A flag on the command line wins over the file.

```toml
[saarlet]
url = "http://gpu-box:8080"         # the node (see above)

[chat]
model = "qwen3-8b"                  # the model to use
context = 32768                     # the model's context window, in tokens (--context)

[permissions]
mode = "ask"                        # ask, auto-edit or auto (--mode)

[agents]
enabled = true                      # subagents (--no-agents)
parallel = 2                        # subagents at once: the requests the model serves at once

[web]                               # web access is off without this section
enabled = true                      # false keeps the section but turns web access off
searxng = "http://127.0.0.1:8888"   # a SearXNG instance, for web_search (no default)
allow_private = false               # allow fetching addresses on your own network

[memory]
enabled = true                      # the project's memory and notes (--no-memory)
keeper = true                       # the memory keeper when you quit the interface
embedding_model = "embed"           # else the node's embedding model is found by its name
```

A file Crimson cannot read is reported when it starts, and the defaults are used.

## The project's permissions

`.crimson/permissions.toml` in the project holds command prefixes that run without asking and ones
that are never run:

```toml
[commands]
allow = ["cargo test", "npm run", "python3 -m pytest"]
deny = ["make deploy"]
```

Crimson writes the allow list when you answer **a** to a command; you can edit the file. A
permissions file that came with the project (a clone, an archive) or was changed by someone else is
not trusted: its allow list is ignored, Crimson says so, and `/trust` approves it as it is now. The
deny list always applies. A command made of several parts (`a && b`, pipes) runs without asking
only if every part is allowed. Commands that are risky in any project ask in every mode, whatever
the allow list says ([the guide](guide.md#modes-and-approvals) lists them).

## The project's instructions

Crimson reads `AGENTS.md` and `CRIMSON.md` in the project's root, if present, into the model's
instructions: how to build and test, conventions, things to avoid. Keep them short and specific;
they are sent with every request.

## Roles

A role is a Markdown file with a header:

```markdown
---
name: tester
description: Writes missing tests for a change
tools: [read_file, grep, glob, edit, write_file, run_command]
model: qwen2.5-coder-7b        # optional: else the lead's model
---
You write tests for the change you are given. …
```

- `~/.crimson/roles/*.md` add roles, or replace a built-in one with the same name, for you.
- `.crimson/roles/*.md` in the project do the same for the project, once you `/trust` them (like
  the permissions file).
- `tools` are any of: `read_file`, `list_files`, `glob`, `grep`, `edit`, `write_file`,
  `run_command`, `todo`, `request_edit`, `web_search`, `web_fetch`, `memory_query`,
  `memory_write`. A role cannot start other agents; the name `lead` is reserved.
- The description is what the lead sees when it chooses a role: say what the role is for.

A role file with a mistake is reported when Crimson starts, and skipped.

## providers.toml

`~/.crimson/providers.toml` lists other model endpoints. For now it is used for the codemaster
([the guide](guide.md#the-codemaster)):

```toml
[[provider]]
name = "big"                       # used in messages and by `crimson key`
url = "http://gpu-box:8080"        # a Saarlet node, or a server with the same API convention
model = "qwen3-32b"
codemaster = true                  # the first provider marked so is the codemaster
context = 32768                    # its context window (default 32768)
# The API key, if the server needs one (one of):
# key_env = "EXAMPLE_API_KEY"      # an environment variable
# key_file = "~/.config/key"       # a file only you can read (chmod 600)
# keychain = true                  # the system keychain, after `crimson key big`
```

`crimson key <name>` asks for the key on the terminal and stores it in the macOS keychain or the
Linux secret service (`secret-tool`), under the service `crimson`. On Windows, use `key_env` or
`key_file`.

## Where Crimson keeps things

```
<project>/.crimson/
  project.toml                    the project's id (kept out of git through .git/info/exclude)
  permissions.toml                commands allowed and denied
  roles/                          the project's roles
~/.crimson/
  config.toml, providers.toml
  roles/                          your roles
  sessions/<project id>/<session id>/
    events.jsonl                  everything in the session, in order
    snapshots/                    files as they were before a change (for /undo)
    output/                       full output of commands whose output was shortened
  projects/<project id>/
    memory/                       the project's memory
    codemaster.toml               the codemaster's choice for the project
  memory/                         notes about you, for every project
  cache/web/                      fetched pages, for a day
```

Session logs and memory hold your code and conversations: they stay on your machine.

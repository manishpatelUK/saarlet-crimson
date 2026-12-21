# 01 Vision and scope

## What Crimson is

A terminal program for writing and changing code with models served by Saarlet on your own
machines. You type a request; Crimson's agents read the project, plan, edit files, run commands and
look things up, and show you what changed as it happens.

Saarlet is the model server. Crimson is one of several separate applications that use it (a designer
for images, documents and video is another). Each application:

- is its own program, installed and updated on its own;
- finds a Saarlet node and uses only the Saarlet API, never Saarlet's internals or admin API;
- works with a single node or a whole cluster (through its head) without changes.

## Who it is for

People who want a coding assistant whose prompts, code and replies stay on machines they control:
teams with code that must not leave the network, people on air-gapped or slow networks, and anyone
who prefers to run their own models.

## The design constraint: local models

Crimson is designed for the models people actually run locally: roughly 7B to 70B parameters, 32k to
128k tokens of context, with tool calling that works but is less reliable than a frontier model's.
Money per token no longer matters, but two costs remain and shape the design:

- **Time.** Prefill and generation run on the user's hardware. A long prompt is slow, every time it
  changes. Crimson keeps each agent's prompt prefix stable so the server's prompt cache can reuse it.
- **Context.** The window is finite. Crimson keeps each agent's context small: subagents do the
  wide reading and return summaries, tool output is shortened, and memory is read in a compact form.

Because calls are free, Crimson may make more of them than a hosted tool would: several memory
lookups to enrich one step, a check pass by a second agent, a retry with a better prompt.

## Version 1: what it does

| Capability | In version 1 |
|---|---|
| **Prompting** | A prompt line; streamed replies; thinking shown on request; stop a reply at once |
| **Agents and roles** | A lead agent that can start subagents in the same session; built-in roles (coder, explorer, researcher, reviewer, memory keeper); subagents run in parallel up to the server's free capacity |
| **Sessions** | Every prompt, reply, tool call and file change is written to `~/.crimson/sessions/`; continue the last session or resume any earlier one |
| **Edit view** | A strip under the prompt lists the files changed so far with lines added and removed; a key opens the diff; changes can be undone |
| **Commands** | Crimson knows the operating system and shell it runs on and runs commands through them; permission modes decide what runs without asking |
| **Web research** | Search the web and read pages, through a search service the user configures |
| **Long-term memory** | Durable notes and a graph of the project, stored in memory-mapped files and queried in a compact text form; embeddings for finding the right starting points (where they come from is still to decide: [03-memory.md](03-memory.md#embeddings-where-they-come-from)) |
| **Codemaster** | Off by default. When on, a stronger model (another model served by Saarlet, or a hosted model with the user's API key) reviews plans and changes and suggests improvements |
| **Distribution** | One self-contained binary per operating system and architecture, downloaded from the website |

## What it does not do (version 1)

- **Not part of Saarlet.** No code is shared with the server, and Crimson does not need any server
  feature beyond the Saarlet API. Where the server can help (reporting a model's context length,
  embeddings), Crimson uses it when present and falls back when not.
- **Not an editor or IDE plugin.** No graphical or web interface.
- **No sandbox.** Commands run as the user, inside the project folder. Permission modes and a
  project-folder fence are the protection, and the documentation says so plainly.
- **No plugin system and no MCP** in version 1.
- **No git commits or pushes** unless the user asks.
- **No image, audio or video input.**
- **Nothing leaves the user's network unless the user turns it on.** Only the codemaster (with a
  hosted model) and web research send anything outside, and each shows that it is on.
- **No telemetry.**

# Crimson planning

Crimson is a terminal coding assistant that runs on models you host yourself with
Saarlet. It is a separate, open-source program: one self-contained binary per
operating system and architecture, which connects to a Saarlet node or cluster through the Saarlet
API.

These files are the design, written for contributors; user documentation is in [docs/](../docs/).
Phases 0 to 5 are built; each phase in [05-phases.md](05-phases.md) records its status and where
the result differs from the design.

| File | What it holds |
|---|---|
| [01-vision-and-scope.md](01-vision-and-scope.md) | What Crimson is for, what it does in its first version, and what it does not do |
| [02-architecture.md](02-architecture.md) | How it is built: the program, the connection to Saarlet, sessions, agents and roles, tools, permissions, the edit view, web research, the codemaster |
| [03-memory.md](03-memory.md) | Long-term memory: a graph and embeddings in memory-mapped files, read in a compact form |
| [04-open-questions.md](04-open-questions.md) | Decisions still to make, each with a recommendation |
| [05-phases.md](05-phases.md) | The phased plan, with each phase's status |

`planning/private/` holds notes that are not published (it is in `.gitignore`).

## Words

- **Saarlet API**: the HTTP API a Saarlet node serves (`/v1/chat/completions`, `/v1/models`, ...).
  It was originally modelled on OpenAI's chat-completions convention, so the request and response
  shapes will look familiar, and Crimson's client follows that convention.
- **Node**: a Saarlet server on one machine. **Head**: the node that serves the API for a cluster.
- **Agent**: one conversation with a model, with its own context, instructions and tools. The agent
  the user talks to is the **lead**; agents it starts are **subagents**.
- **Role**: a named kind of agent (coder, explorer, researcher, ...): its instructions, its tools
  and the model it prefers.
- **Codemaster**: an optional, stronger model that reviews the plan and the changes and makes
  suggestions. It advises only.

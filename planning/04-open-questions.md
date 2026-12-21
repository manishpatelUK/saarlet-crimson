# 04 Open questions

All answered on 2026-12-21; the decisions are now in the other files. New questions go here.

| # | Question | Decision |
|---|---|---|
| 1 | Language | **Rust** ([02 §1](02-architecture.md#1-the-program)). Go's terminal libraries were weighed and offer nothing Crimson needs that Rust's lack |
| 2 | Open-source licence | **Apache-2.0** (the repository's `LICENSE`) |
| 3 | Where does the designer keep its sessions? | In its own home folder, `~/.<designer>/` (name not chosen), with the same layout. Crimson's is `~/.crimson/sessions/<project-id>/<session-id>/` |
| 5 | First web search service | **SearXNG** (self-hosted, no key); one keyed search API after |
| 6 | Can a subagent ask for a different served model? | **Yes**, through the role's `model` and `spawn_agent(model?)`; default is the lead's model |
| 7 | Do subagents other than the coder edit? | **No.** They call `request_edit`; the edit queue keeps every request until it is done or declined ([02 §4](02-architecture.md#4-agents-and-roles)) |
| 8 | Measuring quality with local models | A small task suite in fixture repositories, run against two or three local models from phase 1 on |
| 9 | Project config in git | `.crimson/project.toml` stays out of git; a committed `crimson.toml` for shared settings may come after version 1 |

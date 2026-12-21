# Task suite

Small, realistic coding tasks that Crimson does without help, each checked by a command afterwards.
They measure how well Crimson works with a given model, and catch regressions in Crimson itself
(tools, instructions, the agent loop).

| Task | What Crimson is asked | Checked by |
|---|---|---|
| `fix-tests` | Make failing unit tests pass (two bugs) | the tests, and hidden tests |
| `add-function` | Add `slugify` to a module from a description, with a test | a test was added; hidden tests |
| `rename` | Rename a function across a package and its tests | no old name left; tests and hidden tests |
| `traceback` | Fix a crash, given only its traceback | the script runs; hidden tests |
| `explain` | Answer a question about the code without changing anything | the answer is right; no file changed |
| `rust-method` | Add a method and its unit test to a Rust crate | `cargo test`, and a test of the method ran |
| `remember` | Session 1: a docstring rule to remember. Session 2: add a function and its test | the new function follows the rule; the old tests are still there |

Each task lives in `tasks/<name>/`: `task.toml` (the prompt, or `sessions`, a list of prompts run as
separate sessions in the same project, and the check), `repo/` (the project
Crimson works in, made a git repository for the run), `hidden/` (files copied in only for the check,
such as tests Crimson never saw), and `solution/` (a reference solution).

## Running it

You need Python 3.11 or later, git, cargo (for the Rust task), a Saarlet node serving a model that
can call tools, and a release build of Crimson (`cargo build --release`).

```sh
python3 eval/run.py --model qwen3-8b --url http://127.0.0.1:8080
python3 eval/run.py --model qwen3-8b --tasks fix-tests,rename --repeat 3
python3 eval/run.py --model qwen3-8b --no-agents     # the lead alone, no subagents
python3 eval/run.py --model qwen3-8b --no-memory     # no memory (the remember task should then fail)
python3 eval/run.py --model qwen2.5-coder-7b --codemaster qwen3-8b   # with a codemaster
python3 eval/run.py --solutions                      # check the checks against the reference solutions
```

Crimson runs with `--mode auto` in a temporary copy of each task, with its own home folder, so your
own `~/.crimson` is not touched. `--keep` keeps the copies (with the session logs) for reading;
`--results file.jsonl` appends one JSON line per task run.

## Results

RESULTS_PLACEHOLDER

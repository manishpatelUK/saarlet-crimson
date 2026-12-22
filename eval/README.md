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

Run on 2026-12-22 with qwen3-8b (Q4_K_M) served by Saarlet on a 24 GB Apple-silicon Mac, context
16384, Crimson at commit `11fee94`. Each task was run twice per setup; a pass means the check passed.
Times are left out: the machine also served the model and was short of memory, so they mostly
measure that.

| Task | Agents on | Codemaster on |
|---|---|---|
| `add-function` | 1/2 | 1/2 |
| `explain` | 2/2 | 2/2 |
| `fix-tests` | 2/2 | 2/2 |
| `remember` | 2/2 | 1/2 |
| `rename` | 2/2 | 1/2 |
| `rust-method` | 2/2 | 2/2 |
| `traceback` | 2/2 | 2/2 |
| **Total** | **13/14** | **11/14** |

What the numbers do and do not show:

- **Subagents.** In these runs the lead never started one: the tasks are small enough to do
  alone. Subagents (a researcher reading a page, a reviewer filing edit requests that a coder then
  does) were checked separately by hand. The suite does not measure whether they help.
- **Codemaster.** The codemaster here was the same model (qwen3-8b), not a bigger one, and it was
  not consulted in these 14 runs: the lead wrote no plan of three steps or more, changed fewer
  than four files, and never tried to finish with a check failing after a change. The difference from "agents on"
  is run-to-run variation. Whether a bigger codemaster helps needs a bigger model and harder tasks.
- **Memory is necessary, not sufficient.** The rule `remember` needs is arbitrary, so it cannot be
  guessed: on an earlier build (`c3d132d`) it failed 3 of 3 runs with `--no-memory`. With memory
  the model still does not always follow it: 2/2 and 1/2 above; on `c3d132d`, 2/2 with agents on,
  1/2 with them off and 0/1 with the codemaster.
- **Failures.** Of the four failures above, the one read in full (`rename`, codemaster on) is the
  model's: it wrote `old_text` from what it expected the files to say, not from what they said, again
  and again. The other three (`add-function` twice, `remember` once) were not read. On earlier
  builds the `add-function` failures read were a missing import with no new test, and a check that
  passed because it ran only the old tests.

Earlier builds, same model and settings, for comparison: `c3d132d` passed 9/14 with agents on and
8/14 with them off; `574f11c` passed 12/14 with agents on. The changes between them came from
reading these runs' sessions: tool calls written as text with broken quotes, docstrings whose
closing `"""` the model wrote as `"`, edits that copied the whole file into `new_text`, a short
file read from the middle, tests added to the module instead of the test file.

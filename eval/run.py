#!/usr/bin/env python3
"""Runs Crimson on the task suite and reports which tasks pass.

Each task in tasks/<name>/ has task.toml (prompt, check), repo/ (the project Crimson works in),
optionally hidden/ (files copied in only for the check, such as tests Crimson never saw), and
solution/ (a reference solution: `--solutions` checks that every check passes on it). A task
passes when its check command exits 0 in the project after Crimson finishes. The check sees
$CRIMSON_ANSWER, a file holding Crimson's final answer.

    python3 eval/run.py --model qwen3-8b [--url http://127.0.0.1:8080] [--crimson target/release/crimson]
                        [--tasks fix-tests,rename] [--repeat 3] [--results eval/results.jsonl]

Needs only Python 3.11+ (tomllib), git, and cargo for the Rust task.
"""
import argparse, json, os, shutil, subprocess, sys, tempfile, time, tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent


def run_task(name, args, attempt):
    task = tomllib.loads((HERE / "tasks" / name / "task.toml").read_text())
    work = Path(tempfile.mkdtemp(prefix=f"crimson-eval-{name}-"))
    repo = work / "repo"
    shutil.copytree(HERE / "tasks" / name / "repo", repo)
    home = work / "home"
    home.mkdir()
    if args.codemaster:
        # A codemaster served by the same node (or --codemaster-url).
        (home / ".crimson").mkdir()
        (home / ".crimson" / "providers.toml").write_text(
            f'[[provider]]\nname = "codemaster"\nurl = "{args.codemaster_url or args.url}"\n'
            f'model = "{args.codemaster}"\ncodemaster = true\n'
        )
    git = lambda *a: subprocess.run(["git", *a], cwd=repo, check=True, capture_output=True)
    git("init", "-q")
    git("-c", "user.name=eval", "-c", "user.email=eval@example.invalid", "add", "-A")
    git("-c", "user.name=eval", "-c", "user.email=eval@example.invalid", "commit", "-qm", "start")
    env = dict(os.environ, HOME=str(home), SAARLET_URL=args.url)
    # Toolchains installed under the real home keep working with the task's own HOME.
    real = Path.home()
    for var, default in [("RUSTUP_HOME", real / ".rustup"), ("CARGO_HOME", real / ".cargo")]:
        if var not in env and default.exists():
            env[var] = str(default)
    prompts = task.get("sessions") or [task["prompt"]]
    base = [args.crimson, "-m", args.model, "--mode", "auto"]
    if args.no_agents:
        base.append("--no-agents")
    if args.no_memory:
        base.append("--no-memory")
    if args.context:
        base += ["--context", str(args.context)]
    start = time.time()
    try:
        if args.solutions:
            # Check the checks: apply the reference solution instead of running Crimson.
            out, err, code = "", "", 0
            for f in (HERE / "tasks" / name / "solution").rglob("*"):
                rel = f.relative_to(HERE / "tasks" / name / "solution")
                if f.is_file() and rel.name == "ANSWER":
                    out = f.read_text()
                elif f.is_file():
                    (repo / rel).parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy(f, repo / rel)
        else:
            # Each prompt is a separate session in the same project and home (only memory carries over).
            out, err, code = "", "", 0
            for prompt in prompts:
                p = subprocess.run(base + ["-p", prompt], cwd=repo, env=env, capture_output=True, text=True,
                                   timeout=args.timeout)
                code, out, err = p.returncode, p.stdout, err + p.stderr
    except subprocess.TimeoutExpired as e:
        code, out, err = "timeout", e.stdout or "", e.stderr or ""
        out = out.decode() if isinstance(out, bytes) else out
        err = err.decode() if isinstance(err, bytes) else err
    secs = time.time() - start
    answer = work / "answer.txt"
    answer.write_text(out)
    hidden = HERE / "tasks" / name / "hidden"
    if hidden.exists():
        for f in hidden.iterdir():
            shutil.copy(f, repo / f.name)
    check = subprocess.run(["bash", "-c", task["check"]], cwd=repo, capture_output=True, text=True,
                           env=dict(os.environ, CRIMSON_ANSWER=str(answer)), timeout=600)
    tools = [l for l in err.splitlines() if l[:1] in ("●", "✗")]
    events = list((home / ".crimson" / "sessions").rglob("events.jsonl"))
    rounds = 0
    for ev in events:
        for line in ev.read_text().splitlines():
            e = json.loads(line)
            if e.get("type") == "message" and e["message"].get("role") == "assistant":
                rounds += 1
    r = {
        "task": name, "attempt": attempt, "model": args.model, "agents": not args.no_agents,
        "memory": not args.no_memory, "codemaster": args.codemaster,
        "passed": check.returncode == 0,
        "crimson_exit": code, "seconds": round(secs, 1), "tool_calls": len(tools),
        "failed_calls": sum(1 for l in tools if l.startswith("✗")), "model_replies": rounds,
        "time": time.strftime("%Y-%m-%dT%H:%M:%S"),
    }
    if not r["passed"] or args.verbose:
        r["stderr_tail"] = err[-1500:]
        r["check_output"] = (check.stdout + check.stderr)[-1500:]
    if not args.keep:
        shutil.rmtree(work, ignore_errors=True)
    else:
        r["dir"] = str(work)
    return r


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--model", default="")
    ap.add_argument("--solutions", action="store_true",
                    help="apply each task's reference solution instead of running Crimson (checks the checks)")
    ap.add_argument("--no-agents", action="store_true", help="run Crimson with --no-agents (no subagents)")
    ap.add_argument("--no-memory", action="store_true", help="run Crimson with --no-memory")
    ap.add_argument("--codemaster", metavar="MODEL", help="use this model as the codemaster")
    ap.add_argument("--codemaster-url", help="the codemaster's node (default: --url)")
    ap.add_argument("--url", default=os.environ.get("SAARLET_URL", "http://127.0.0.1:8080"))
    ap.add_argument("--crimson", default=str(HERE.parent / "target" / "release" / "crimson"))
    ap.add_argument("--tasks", help="comma-separated task names (default: all)")
    ap.add_argument("--repeat", type=int, default=1)
    ap.add_argument("--timeout", type=int, default=900, help="seconds per task")
    ap.add_argument("--context", type=int)
    ap.add_argument("--results", help="append each result as a JSON line to this file")
    ap.add_argument("--keep", action="store_true", help="keep the work folders")
    ap.add_argument("--verbose", action="store_true")
    args = ap.parse_args()
    if not args.model and not args.solutions:
        ap.error("--model is required (or --solutions)")
    names = args.tasks.split(",") if args.tasks else sorted(p.name for p in (HERE / "tasks").iterdir() if p.is_dir())
    results = []
    for attempt in range(1, args.repeat + 1):
        for name in names:
            r = run_task(name, args, attempt)
            results.append(r)
            mark = "pass" if r["passed"] else "FAIL"
            print(f"{mark}  {name:<14} {r['seconds']:>6} s  {r['tool_calls']:>2} tool calls "
                  f"({r['failed_calls']} failed), {r['model_replies']} replies", flush=True)
            if not r["passed"]:
                print("      " + r.get("check_output", "").strip().replace("\n", "\n      ")[-600:], flush=True)
            if args.results:
                with open(args.results, "a") as f:
                    f.write(json.dumps(r) + "\n")
    passed = sum(r["passed"] for r in results)
    print(f"\n{args.model}: {passed}/{len(results)} passed")
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    sys.exit(main())

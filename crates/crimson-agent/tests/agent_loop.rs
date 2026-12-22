//! The agent loop against a scripted fake model: tool calls, approvals, undo, stopping.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crimson_agent::{Agent, AgentEvent, Approval, CODING_TOOLS, Env, TurnEnd};
use crimson_api::{Client, Role};
use crimson_session::{Event, Home, Project, Session};
use crimson_tools::{Fence, Mode, Permissions, Platform, Workspace};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// A scripted reply: text, or tool calls `(name, arguments)`.
#[derive(Clone)]
enum Say {
    Text(&'static str),
    Calls(Vec<(&'static str, Value)>),
    /// Text, then calls, in one reply.
    Both(&'static str, Vec<(&'static str, Value)>),
}

/// Serves the script in order; records every request body.
async fn fake_model(script: Vec<Say>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let script = Arc::new(Mutex::new(script.into_iter()));
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let (script, seen) = (script.clone(), seen2.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                let (head_end, len) = loop {
                    let n = s.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                            .unwrap_or(0);
                        break (p + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = s.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body: Value = serde_json::from_slice(&buf[head_end..head_end + len]).unwrap();
                seen.lock().unwrap().push(body);
                let say = script.lock().unwrap().next().unwrap_or(Say::Text("(script ended)"));
                let chunk = |delta: Value, finish: Value| {
                    format!("data: {}\n\n", json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}))
                };
                let mut sse = String::new();
                match say {
                    Say::Text(t) => {
                        for w in t.split_inclusive(' ') {
                            sse.push_str(&chunk(json!({"content": w}), Value::Null));
                        }
                        sse.push_str(&chunk(json!({}), json!("stop")));
                    }
                    Say::Calls(_) | Say::Both(..) => {
                        let calls = match say {
                            Say::Calls(c) => c,
                            Say::Both(t, c) => {
                                sse.push_str(&chunk(json!({"content": t}), Value::Null));
                                c
                            }
                            Say::Text(_) => unreachable!(),
                        };
                        for (i, (name, args)) in calls.into_iter().enumerate() {
                            sse.push_str(&chunk(
                                json!({"tool_calls": [{"index": i, "id": format!("call_{i}_{name}"), "type": "function",
                                    "function": {"name": name, "arguments": args.to_string()}}]}),
                                Value::Null,
                            ));
                        }
                        sse.push_str(&chunk(json!({}), json!("tool_calls")));
                    }
                }
                sse.push_str("data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":10}}\n\ndata: [DONE]\n\n");
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(sse.as_bytes()).await;
            });
        }
    });
    (url, seen)
}

struct Fixture {
    root: std::path::PathBuf,
    env: Env,
    rx: mpsc::UnboundedReceiver<AgentEvent>,
    session: Arc<Mutex<Session>>,
}

fn fixture(name: &str, url: &str, mode: Mode, interactive: bool) -> Fixture {
    let base = std::env::temp_dir().join(format!("crimson-agent-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("proj");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
    let project = Project::open(&root).unwrap();
    let session = Arc::new(Mutex::new(Session::create(&Home::new(base.join("home")), &project, "m").unwrap()));
    let (tx, rx) = mpsc::unbounded_channel();
    let ws = Workspace::new(Fence::new(&root).unwrap(), Platform::detect(), None);
    let mut env = Env::new(Client::new(url), ws, Permissions { mode, ..Default::default() }, tx, interactive);
    env.permissions_file =
        Some(crimson_agent::trust::PermissionsPaths::new(&project.local_dir(), &base.join("home/projects/p")));
    env.session = Some(session.clone());
    Fixture { root: project.root, env, rx, session }
}

fn agent() -> Agent {
    Agent::new("lead", "m", "You are a test.".into(), CODING_TOOLS, 32768)
}

#[tokio::test]
async fn edits_a_file_and_answers() {
    let (url, seen) = fake_model(vec![
        Say::Calls(vec![("read_file", json!({"path": "calc.py"}))]),
        Say::Calls(vec![("edit", json!({"path": "calc.py", "old_text": "a - b", "new_text": "a + b"}))]),
        Say::Text("Fixed add: it subtracted."),
        Say::Calls(vec![("run_command", json!({"command": "echo checked"}))]),
        Say::Text("Fixed add: it subtracted, and checked."),
    ])
    .await;
    let mut f = fixture("edit", &url, Mode::Auto, true);
    f.session.lock().unwrap().begin_turn();
    let mut a = agent();
    let end = a.turn("fix add", &f.env, &CancellationToken::new()).await;
    // The first answer came without checking: the model was sent back once to run something.
    assert_eq!(end, TurnEnd::Done("Fixed add: it subtracted, and checked.".into()));
    assert_eq!(std::fs::read_to_string(f.root.join("calc.py")).unwrap(), "def add(a, b):\n    return a + b\n");

    // The second request carried the first call's result, matched by id; tools were offered.
    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 5);
    let msgs = reqs[1]["messages"].as_array().unwrap();
    let last = msgs.last().unwrap();
    assert_eq!(last["role"], "tool");
    assert_eq!(last["tool_call_id"], "call_0_read_file");
    assert!(last["content"].as_str().unwrap().contains("1│def add(a, b):"));
    assert!(reqs[0]["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "edit"));
    use Role::*;
    assert_eq!(
        a.messages.iter().map(|m| m.role).collect::<Vec<_>>(),
        [System, User, Assistant, Tool, Assistant, Tool, Assistant, User, Assistant, Tool, Assistant]
    );

    // Events reached the interface; the log has the change; undo restores the file.
    let mut saw_change = false;
    while let Ok(ev) = f.rx.try_recv() {
        if let AgentEvent::ToolDone { change: Some(c), .. } = ev {
            saw_change |= c.rel == "calc.py";
        }
    }
    assert!(saw_change);
    let dir = f.session.lock().unwrap().dir.clone();
    let events = crimson_session::read_events(&dir.join("events.jsonl")).unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::Change { path, added: 1, removed: 1, .. } if path == "calc.py")));
    f.session.lock().unwrap().undo().unwrap();
    assert!(std::fs::read_to_string(f.root.join("calc.py")).unwrap().contains("a - b"));
}

#[tokio::test]
async fn ask_mode_asks_and_respects_the_answer() {
    let (url, _) = fake_model(vec![
        Say::Calls(vec![("edit", json!({"path": "calc.py", "old_text": "a - b", "new_text": "a * b"}))]),
        Say::Text("Asked."),
    ])
    .await;
    let mut f = fixture("ask", &url, Mode::Ask, true);
    let mut a = agent();
    let env = f.env.clone();
    let task = tokio::spawn(async move { a.turn("change it", &env, &CancellationToken::new()).await });
    // Decline with a reason.
    loop {
        match f.rx.recv().await.unwrap() {
            AgentEvent::Approval(r) => {
                assert!(r.title.starts_with("edit calc.py"));
                r.reply.send(Approval::No(Some("use addition".into()))).unwrap();
                break;
            }
            _ => continue,
        }
    }
    assert_eq!(task.await.unwrap(), TurnEnd::Done("Asked.".into()));
    assert!(std::fs::read_to_string(f.root.join("calc.py")).unwrap().contains("a - b"), "declined: unchanged");
}

#[tokio::test]
async fn without_a_terminal_asking_is_refused() {
    let (url, seen) =
        fake_model(vec![Say::Calls(vec![("run_command", json!({"command": "echo hi"}))]), Say::Text("ok")]).await;
    let f = fixture("headless", &url, Mode::AutoEdit, false);
    let mut a = agent();
    assert_eq!(a.turn("run it", &f.env, &CancellationToken::new()).await, TurnEnd::Done("ok".into()));
    let reqs = seen.lock().unwrap().clone();
    let result = reqs[1]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert!(result.starts_with("Not done: this needs the user's approval"), "{result}");
}

#[tokio::test]
async fn stopping_mid_command_keeps_the_conversation_valid() {
    let cmd = if cfg!(windows) { "Start-Sleep -Seconds 30" } else { "sleep 30" };
    let (url, _) = fake_model(vec![Say::Calls(vec![
        ("run_command", json!({"command": cmd})),
        ("read_file", json!({"path": "calc.py"})),
    ])])
    .await;
    let f = fixture("stop", &url, Mode::Auto, true);
    let mut a = agent();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        c2.cancel();
    });
    let t = std::time::Instant::now();
    assert_eq!(a.turn("wait", &f.env, &cancel).await, TurnEnd::Stopped);
    assert!(t.elapsed() < Duration::from_secs(10));
    // Both calls have results, so the next request is valid.
    let tools: Vec<_> = a.messages.iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(tools.len(), 2);
    assert!(tools[0].content.contains("stopped by the user"), "{}", tools[0].content);
    assert_eq!(tools[1].content, "Not run: the user stopped the turn.");
}

#[tokio::test]
async fn near_the_context_limit_the_conversation_is_summarised() {
    let (url, seen) = fake_model(vec![
        Say::Calls(vec![("read_file", json!({"path": "big.txt"}))]),
        Say::Text("The user asked to read big.txt; it holds 300 lines of filler."),
        Say::Text("done"),
    ])
    .await;
    let f = fixture("compact", &url, Mode::Ask, true);
    std::fs::write(f.root.join("big.txt"), "filler line\n".repeat(300)).unwrap();
    let mut a = Agent::new("lead", "m", "sys".into(), CODING_TOOLS, 400);
    assert_eq!(a.turn("read big.txt", &f.env, &CancellationToken::new()).await, TurnEnd::Done("done".into()));

    // The second request was the summariser's: its own instructions, no tools.
    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    assert!(reqs[1]["messages"][0]["content"].as_str().unwrap().starts_with("You summarise"));
    assert!(reqs[1].get("tools").is_none_or(|t| t.as_array().is_some_and(|a| a.is_empty())));
    // The third went on with the system message, the summary, and the kept call with its result.
    let roles: Vec<&str> =
        reqs[2]["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool"]);
    assert!(reqs[2]["messages"][1]["content"].as_str().unwrap().contains("300 lines of filler"));

    let dir = f.session.lock().unwrap().dir.clone();
    let events = crimson_session::read_events(&dir.join("events.jsonl")).unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::Compacted { kept: 2, .. })));
}

#[tokio::test]
async fn a_reviewer_subagent_asks_for_an_edit_and_the_lead_declines_it() {
    let (url, seen) = fake_model(vec![
        // lead
        Say::Calls(vec![("spawn_agent", json!({"role": "reviewer", "task": "Review calc.py's add."}))]),
        // reviewer-1, asking twice for the same edit
        Say::Calls(vec![
            ("request_edit", json!({"path": "calc.py", "what": "use a + b", "why": "add subtracts"})),
            ("request_edit", json!({"path": "calc.py", "what": "Use a + b", "why": "again"})),
        ]),
        Say::Text("add subtracts; asked for a fix."),
        // lead: answers with the request still open, is sent back, resolves it
        Say::Text("Reviewed early."),
        Say::Calls(vec![("resolve_edit", json!({"id": 1, "done": false, "note": "the user wants it as it is"}))]),
        Say::Text("Reviewed."),
    ])
    .await;
    let f = fixture("review", &url, Mode::Ask, true);
    let mut a = Agent::new("lead", "m", "sys".into(), crimson_agent::LEAD_TOOLS, 32768);
    assert_eq!(a.turn("review add", &f.env, &CancellationToken::new()).await, TurnEnd::Done("Reviewed.".into()));

    let reqs = seen.lock().unwrap().clone();
    // The reviewer got its role's instructions and tools, not the lead's.
    assert!(reqs[1]["messages"][0]["content"].as_str().unwrap().starts_with("You are a reviewer"));
    let tools: Vec<&str> =
        reqs[1]["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap()).collect();
    assert!(tools.contains(&"request_edit") && !tools.contains(&"edit") && !tools.contains(&"spawn_agent"));
    // The lead got the answer and the request.
    let result = reqs[3]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert!(result.starts_with("reviewer-1 (reviewer) answered:\nadd subtracts"), "{result}");
    assert!(result.contains("#1 calc.py — use a + b (asked by reviewer-1: add subtracts)"), "{result}");
    // The second, identical request was not queued.
    let dup = reqs[2]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert!(dup.contains("already on the queue as edit request #1"), "{dup}");
    // The early answer was sent back.
    let nudge = reqs[4]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert!(nudge.starts_with("Edit requests #1 are still open"), "{nudge}");
    let q = f.env.edits.lock().unwrap().clone();
    assert_eq!(q.items.len(), 1);
    assert!(matches!(&q.items[0].state, crimson_agent::edits::EditState::Declined { by, .. } if by == "lead"));

    // Both are in the log, so a resumed session has the queue.
    let dir = f.session.lock().unwrap().dir.clone();
    let events = crimson_session::read_events(&dir.join("events.jsonl")).unwrap();
    assert_eq!(crimson_agent::edits::EditQueue::from_events(&events).items, q.items);
}

#[tokio::test]
async fn subagents_wait_for_a_free_slot() {
    let (url, seen) = fake_model(vec![
        Say::Calls(vec![
            ("spawn_agent", json!({"role": "explorer", "task": "Find add."})),
            ("spawn_agent", json!({"role": "explorer", "task": "Find mean."})),
            ("spawn_agent", json!({"role": "astronaut", "task": "Fly."})),
        ]),
        Say::Text("add is in calc.py"),
        Say::Text("there is no mean"),
        Say::Text("done"),
    ])
    .await;
    let mut f = fixture("slots", &url, Mode::Ask, true);
    f.env.slots = Arc::new(tokio::sync::Semaphore::new(1));
    let mut a = Agent::new("lead", "m", "sys".into(), crimson_agent::LEAD_TOOLS, 32768);
    assert_eq!(a.turn("explore", &f.env, &CancellationToken::new()).await, TurnEnd::Done("done".into()));
    let results: Vec<String> = a.messages.iter().filter(|m| m.role == Role::Tool).map(|m| m.content.clone()).collect();
    assert_eq!(results.len(), 3);
    assert!(results[0].ends_with("add is in calc.py") && results[1].ends_with("there is no mean"), "{results:?}");
    assert!(results[2].starts_with("Error: there is no role `astronaut`"), "{}", results[2]);
    // With one slot the second explorer started only after the first answered.
    let mut started = Vec::new();
    while let Ok(ev) = f.rx.try_recv() {
        match ev {
            AgentEvent::AgentStart { agent, .. } => started.push(format!("start {agent}")),
            AgentEvent::AgentDone { agent, .. } => started.push(format!("done {agent}")),
            _ => {}
        }
    }
    assert_eq!(started, ["start explorer-1", "done explorer-1", "start explorer-2", "done explorer-2"]);
    assert_eq!(seen.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn the_codemaster_reviews_the_plan() {
    // The lead's model and the codemaster's model share the fake node; replies come in order.
    let (url, seen) = fake_model(vec![
        Say::Calls(vec![(
            "todo",
            json!({"items": [{"text": "read calc.py", "done": false}, {"text": "fix add", "done": false},
                             {"text": "run the tests", "done": false}]}),
        )]),
        Say::Text("Also check that subtract is not broken the same way."),
        Say::Text("Planned, and I will check subtract too."),
    ])
    .await;
    let mut f = fixture("codemaster", &url, Mode::Auto, true);
    let providers = vec![crimson_agent::codemaster::Provider {
        name: "big".into(),
        url: url.clone(),
        model: "big-model".into(),
        codemaster: true,
        key_env: None,
        key_file: None,
        keychain: false,
        context: None,
    }];
    let cm = crimson_agent::codemaster::Codemaster::from_providers(&providers).unwrap().unwrap();
    assert!(!cm.hosted);
    f.env.codemaster = Some(Arc::new(cm));
    f.env.codemaster_on.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut a = Agent::new("lead", "m", "You are a test.".into(), crimson_agent::LEAD_TOOLS, 32768);
    let end = a.turn("fix add in calc.py", &f.env, &CancellationToken::new()).await;
    assert_eq!(end, TurnEnd::Done("Planned, and I will check subtract too.".into()));
    let seen = seen.lock().unwrap();
    // The second request went to the codemaster, with no tools, and held the task and the plan.
    assert_eq!(seen[1]["model"], "big-model");
    assert!(seen[1].get("tools").is_none());
    let sent = seen[1]["messages"][1]["content"].as_str().unwrap();
    assert!(sent.contains("fix add in calc.py") && sent.contains("[ ] run the tests"), "{sent}");
    // The lead got the advice with the todo result.
    let to_lead = seen[2]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert!(to_lead.contains("Also check that subtract"), "{to_lead}");
    let mut advice = false;
    while let Ok(ev) = f.rx.try_recv() {
        advice |= matches!(ev, AgentEvent::Advice { ref from, .. } if from == "big");
    }
    assert!(advice);
}

#[tokio::test]
async fn a_tool_call_written_as_text_is_sent_back() {
    let (url, seen) = fake_model(vec![
        // Cut off: no repair can read it, so it goes back to the model.
        Say::Text("<tool_call>\n{\"name\": \"edit\", \"arguments\": {\"path\": \"calc.py\", \"old_text\": \"a"),
        Say::Text("Done."),
    ])
    .await;
    let f = fixture("garbled", &url, Mode::Auto, true);
    let end = agent().turn("do it", &f.env, &CancellationToken::new()).await;
    assert_eq!(end, TurnEnd::Done("Done.".into()));
    let seen = seen.lock().unwrap();
    let last = seen[1]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert!(last.contains("could not be read"), "{last}");
}

#[tokio::test]
async fn a_stuck_model_is_stopped() {
    let bad = || Say::Calls(vec![("edit", json!({"path": "calc.py", "old_text": "nope", "new_text": "x"}))]);
    let (url, _) = fake_model(vec![bad(), bad(), bad(), bad(), bad(), Say::Text("never")]).await;
    let f = fixture("stuck", &url, Mode::Auto, true);
    match agent().turn("do it", &f.env, &CancellationToken::new()).await {
        TurnEnd::Failed(m) => assert!(m.contains("same failing call 4 times"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_broken_text_call_before_a_real_one_runs_first() {
    let (url, seen) = fake_model(vec![
        Say::Calls(vec![("read_file", json!({"path": "calc.py"}))]),
        Say::Both(
            "Fixing it.<tool_call>\n{\"name\": \"edit\", \"arguments\": {\"path\": \"calc.py\", \"old_text\": \"a - b\", \"new_text\": \"a + b  # \"sum\"\"}}\n</tool_call>",
            vec![("run_command", json!({"command": "echo ran"}))],
        ),
        Say::Text("Fixed."),
    ])
    .await;
    let f = fixture("textcall", &url, Mode::Auto, true);
    let end = agent().turn("fix add", &f.env, &CancellationToken::new()).await;
    assert_eq!(end, TurnEnd::Done("Fixed.".into()));
    assert_eq!(
        std::fs::read_to_string(f.root.join("calc.py")).unwrap(),
        "def add(a, b):\n    return a + b  # \"sum\"\n"
    );
    // The edit ran before the command: the third request holds both results, edit first.
    let seen = seen.lock().unwrap();
    let msgs = seen[2]["messages"].as_array().unwrap();
    let results: Vec<&str> =
        msgs.iter().filter(|m| m["role"] == "tool").map(|m| m["content"].as_str().unwrap()).collect();
    let n = results.len();
    assert!(results[n - 2].starts_with("edited calc.py"), "{results:?}");
    assert!(results[n - 1].contains("ran"), "{results:?}");
}

#[tokio::test]
async fn the_codemaster_looks_at_a_check_that_still_fails() {
    let (url, seen) = fake_model(vec![
        Say::Calls(vec![("edit", json!({"path": "calc.py", "old_text": "a - b", "new_text": "a * b"}))]),
        Say::Calls(vec![("run_command", json!({"command": "echo 'FAIL: test_add' && exit 3"}))]),
        Say::Text("Done."),
        // the codemaster
        Say::Text("add multiplies now: it should return a + b."),
        // the lead, sent back with the advice
        Say::Text("It still fails; add should return a + b, which I have not done."),
    ])
    .await;
    let mut f = fixture("cmfail", &url, Mode::Auto, true);
    let providers = vec![crimson_agent::codemaster::Provider {
        name: "big".into(),
        url: url.clone(),
        model: "big-model".into(),
        codemaster: true,
        key_env: None,
        key_file: None,
        keychain: false,
        context: None,
    }];
    let cm = crimson_agent::codemaster::Codemaster::from_providers(&providers).unwrap().unwrap();
    f.env.codemaster = Some(Arc::new(cm));
    f.env.codemaster_on.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut a = Agent::new("lead", "m", "You are a test.".into(), crimson_agent::LEAD_TOOLS, 32768);
    let end = a.turn("fix add in calc.py", &f.env, &CancellationToken::new()).await;
    assert!(matches!(end, TurnEnd::Done(ref t) if t.starts_with("It still fails")), "{end:?}");
    let seen = seen.lock().unwrap();
    // The codemaster got the task, the diff and the failing check.
    assert_eq!(seen[3]["model"], "big-model");
    let sent = seen[3]["messages"][1]["content"].as_str().unwrap();
    assert!(sent.contains("fix add in calc.py") && sent.contains("+    return a * b"), "{sent}");
    assert!(sent.contains("The check that fails:\n$ echo") && sent.contains("FAIL: test_add"), "{sent}");
    // The lead was sent back with the advice.
    let to_lead = seen[4]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert!(to_lead.contains("Your last command after changing files failed"), "{to_lead}");
    assert!(to_lead.contains("looked at the failure:\nadd multiplies now"), "{to_lead}");
}

#[tokio::test]
async fn a_lead_is_sent_back_once_to_check_and_once_for_a_failing_check() {
    let (url, seen) = fake_model(vec![
        Say::Calls(vec![("edit", json!({"path": "calc.py", "old_text": "a - b", "new_text": "a * b"}))]),
        Say::Text("Done."),
        // sent back to check
        Say::Calls(vec![("run_command", json!({"command": "echo 'FAIL: test_add' && exit 3"}))]),
        Say::Text("Done, it is fine."),
        // sent back for the failing check
        Say::Text("The test still fails: add multiplies."),
    ])
    .await;
    let f = fixture("twonudges", &url, Mode::Auto, true);
    let end = agent().turn("fix add", &f.env, &CancellationToken::new()).await;
    assert_eq!(end, TurnEnd::Done("The test still fails: add multiplies.".into()));
    let seen = seen.lock().unwrap();
    let last =
        |i: usize| seen[i]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert!(last(2).starts_with("You changed files but ran nothing"), "{}", last(2));
    assert!(last(4).starts_with("Your last command after changing files failed"), "{}", last(4));
}

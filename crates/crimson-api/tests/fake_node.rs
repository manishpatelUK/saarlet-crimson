//! The client against a fake Saarlet node in this process: what CI can check on every OS.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crimson_api::{ApiError, ChatEvent, ChatRequest, Client, Message, Role, Usage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// What the fake node does with a request.
#[derive(Clone)]
enum Reply {
    Json(u16, &'static str),
    /// SSE body written a few bytes at a time.
    Stream(String),
    /// SSE events forever, one every 10 ms, until the client goes away (then sets the flag).
    Endless(Arc<AtomicBool>),
}

async fn fake_node(route: impl Fn(&str) -> Reply + Send + Sync + 'static) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let route = Arc::new(route);
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let route = route.clone();
            tokio::spawn(async move { serve(s, &*route).await });
        }
    });
    format!("http://{addr}")
}

async fn serve(mut s: TcpStream, route: &(dyn Fn(&str) -> Reply + Send + Sync)) {
    // Read the head and (by Content-Length) the body; one request per connection.
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        let n = s.read(&mut tmp).await.unwrap();
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let len: usize = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
        .unwrap_or(0);
    while buf.len() < head_end + len {
        let n = s.read(&mut tmp).await.unwrap();
        buf.extend_from_slice(&tmp[..n]);
    }
    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
    match route(&path) {
        Reply::Json(status, body) => {
            let r = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(r.as_bytes()).await;
        }
        Reply::Stream(body) => {
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await;
            for c in body.as_bytes().chunks(3) {
                if s.write_all(c).await.is_err() {
                    return;
                }
                let _ = s.flush().await;
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        Reply::Endless(gone) => {
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await;
            loop {
                let ev = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"x\"},\"finish_reason\":null}]}\n\n";
                if s.write_all(ev.as_bytes()).await.is_err() || s.flush().await.is_err() {
                    gone.store(true, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}

fn delta(t: &str) -> String {
    format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":{}}},\"finish_reason\":null}}]}}\n\n",
        serde_json::to_string(t).unwrap()
    )
}

fn request() -> ChatRequest {
    ChatRequest { model: "m".into(), messages: vec![Message::new(Role::User, "hi")], ..Default::default() }
}

#[tokio::test]
async fn health_and_models() {
    let url = fake_node(|p| match p {
        "/health" => Reply::Json(503, r#"{"status":"unavailable","licence":"EXPIRED","message":"renew"}"#),
        "/v1/models" => Reply::Json(
            200,
            r#"{"object":"list","data":[{"id":"qwen","object":"model","created":1,"owned_by":"saarlet"},{"id":"embed","object":"model","created":1,"owned_by":"saarlet"}]}"#,
        ),
        _ => Reply::Json(404, "{}"),
    })
    .await;
    let c = Client::new(&format!("{url}/v1/"));
    let h = c.health().await.unwrap();
    assert!(!h.serving);
    assert_eq!(h.licence.as_deref(), Some("EXPIRED"));
    let ids: Vec<String> = c.models().await.unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, ["qwen", "embed"]);
}

#[tokio::test]
async fn a_reply_in_tiny_pieces() {
    let body = format!(
        "{}{}{}data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n",
        delta("<think>é"),
        delta("思</think>"),
        delta("Hello, wörld")
    );
    let url = fake_node(move |_| Reply::Stream(body.clone())).await;
    let mut s = Client::new(&url).chat(&request()).await.unwrap();
    let mut text = String::new();
    let mut rest = Vec::new();
    while let Some(e) = s.next().await {
        match e.unwrap() {
            ChatEvent::Delta(t) => text.push_str(&t),
            other => rest.push(other),
        }
    }
    assert_eq!(text, "<think>é思</think>Hello, wörld");
    assert_eq!(
        rest,
        vec![ChatEvent::Finish("stop".into()), ChatEvent::Usage(Usage { prompt_tokens: 3, completion_tokens: 4 })]
    );
}

#[tokio::test]
async fn errors_before_and_during_a_reply() {
    let url = fake_node(|_| {
        Reply::Json(
            400,
            r#"{"error":{"message":"prompt: this model is an embedding model: it makes embeddings (/v1/embeddings), not text","type":"invalid_request_error","param":"prompt","code":"invalid_request"}}"#,
        )
    })
    .await;
    let e = Client::new(&url).chat(&request()).await.err().unwrap();
    assert!(e.to_string().contains("embedding model"), "{e}");

    let body = format!("{}data: {{\"error\":{{\"message\":\"the engine stopped\"}}}}\n\n", delta("part"));
    let url = fake_node(move |_| Reply::Stream(body.clone())).await;
    let mut s = Client::new(&url).chat(&request()).await.unwrap();
    assert_eq!(s.next().await.unwrap().unwrap(), ChatEvent::Delta("part".into()));
    let e = s.next().await.unwrap().unwrap_err();
    assert_eq!(e.to_string(), "the engine stopped");
    assert!(s.next().await.is_none());
}

#[tokio::test]
async fn dropping_the_stream_closes_the_connection() {
    let gone = Arc::new(AtomicBool::new(false));
    let g = gone.clone();
    let url = fake_node(move |_| Reply::Endless(g.clone())).await;
    let mut s = Client::new(&url).chat(&request()).await.unwrap();
    for _ in 0..3 {
        assert!(matches!(s.next().await, Some(Ok(ChatEvent::Delta(_)))));
    }
    drop(s);
    for _ in 0..200 {
        if gone.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the node kept writing: the connection was not closed");
}

#[tokio::test]
async fn nobody_listening() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    let e = Client::new(&url).models().await.unwrap_err();
    assert!(matches!(e, ApiError::Unreachable { .. }), "{e:?}");
    assert!(e.to_string().starts_with(&format!("cannot reach the Saarlet node at {url}")), "{e}");
}

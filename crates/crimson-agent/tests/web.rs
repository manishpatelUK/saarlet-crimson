//! The web tools against local servers.

use crimson_agent::web::{self, WebConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers every request with the reply for its path.
async fn server(routes: Vec<(&'static str, String)>) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let routes = routes.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let reply = routes
                    .iter()
                    .find(|(p, _)| path.starts_with(p))
                    .map(|(_, r)| r.clone())
                    .unwrap_or_else(|| "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into());
                let _ = s.write_all(reply.as_bytes()).await;
            });
        }
    });
    base
}

fn ok(ctype: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn search_and_fetch() {
    let json =
        r#"{"results":[{"title":"Rust 1.90","url":"https://blog.rust-lang.org/x","content":"Rust 1.90 is out"}]}"#;
    let page = "<html><head><title>Release notes</title></head><body><nav>menu</nav><h2>Changes</h2><p>Faster builds.</p></body></html>";
    let base = server(vec![
        ("/search", ok("application/json", json)),
        ("/old", "HTTP/1.1 301 Moved\r\nLocation: /new\r\nContent-Length: 0\r\n\r\n".into()),
        ("/new", ok("text/html; charset=utf-8", page)),
        ("/bin", ok("application/octet-stream", "\u{0}\u{1}")),
    ])
    .await;
    let dir = std::env::temp_dir().join(format!("crimson-web-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = WebConfig { searxng: Some(base.clone()), allow_private: true, cache_dir: Some(dir.clone()) };

    let r = web::search("rust release", &cfg, 5).await.unwrap();
    assert!(r.contains("1. Rust 1.90\n   https://blog.rust-lang.org/x\n   Rust 1.90 is out"), "{r}");

    let p = web::fetch(&format!("{base}/old"), &cfg).await.unwrap();
    assert_eq!(p.url, format!("{base}/new"));
    assert_eq!(p.title.as_deref(), Some("Release notes"));
    assert!(p.text.contains("## Changes") && p.text.contains("Faster builds.") && !p.text.contains("menu"));
    // Cached: the same answer without the server's help.
    assert!(std::fs::read_dir(&dir).unwrap().count() == 1);
    let again = web::fetch(&format!("{base}/old"), &cfg).await.unwrap();
    assert_eq!(again.text, p.text);

    let e = web::fetch(&format!("{base}/bin"), &cfg).await.err().unwrap();
    assert!(e.contains("cannot read as text"), "{e}");
    let e = web::fetch(&format!("{base}/missing"), &cfg).await.err().unwrap();
    assert!(e.contains("404"), "{e}");

    // Without allow_private the same local server is refused.
    let strict = WebConfig { allow_private: false, ..cfg };
    let e = web::fetch(&format!("{base}/x"), &strict).await.err().unwrap();
    assert!(e.contains("private network"), "{e}");
}

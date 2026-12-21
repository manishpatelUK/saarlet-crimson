//! The HTTP client: `/health`, `/v1/models`, and `POST /v1/chat/completions` streamed.
//!
//! Dropping a [`ChatStream`] closes the connection, which makes the node stop generating and free
//! the request's slot at once: that is how "stop" works.

use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::sse::SseParser;

/// Errors, worded for the person at the terminal.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The node could not be reached at all.
    #[error("cannot reach the Saarlet node at {url}: {reason}")]
    Unreachable { url: String, reason: String },
    /// The node answered with an error.
    #[error("{message}")]
    Server { status: u16, message: String, param: Option<String>, code: Option<String> },
    /// The node's answer was not what the Saarlet API describes.
    #[error("unexpected answer from the Saarlet node: {0}")]
    Protocol(String),
    /// The connection broke during a reply.
    #[error("the connection to the Saarlet node broke: {0}")]
    Broken(String),
    /// The node's queue is full (429): try again after `retry_after`.
    #[error("the Saarlet node is busy: {message}")]
    Busy { message: String, retry_after: Option<Duration> },
}

/// `GET /health`.
#[derive(Debug, Clone, Deserialize)]
pub struct Health {
    pub status: String,
    #[serde(default)]
    pub licence: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    /// Whether the node answered 200 (serving) rather than 503.
    #[serde(skip)]
    pub serving: bool,
}

/// One entry of `GET /v1/models`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub owned_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    /// A tool's result, answering one of the assistant's tool calls.
    Tool,
}

/// A call the model asks for: arguments are JSON text, as the model wrote them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// One message of a conversation. Serialised as it is stored in a session; [`Message::wire`] gives
/// the Saarlet API's form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Message { role, content: content.into(), tool_calls: Vec::new(), tool_call_id: None }
    }

    /// The result of the tool call `id`.
    pub fn tool_result(id: impl Into<String>, content: impl Into<String>) -> Self {
        Message { role: Role::Tool, content: content.into(), tool_calls: Vec::new(), tool_call_id: Some(id.into()) }
    }

    /// The message as the Saarlet API takes it.
    pub fn wire(&self) -> serde_json::Value {
        let mut m = serde_json::json!({"role": self.role});
        m["content"] = if self.content.is_empty() && !self.tool_calls.is_empty() {
            serde_json::Value::Null
        } else {
            self.content.clone().into()
        };
        if !self.tool_calls.is_empty() {
            m["tool_calls"] = self
                .tool_calls
                .iter()
                .map(|c| {
                    serde_json::json!({"id": c.id, "type": "function",
                        "function": {"name": c.name, "arguments": c.arguments}})
                })
                .collect();
        }
        if let Some(id) = &self.tool_call_id {
            m["tool_call_id"] = id.clone().into();
        }
        m
    }
}

/// A tool the model may call.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON schema of the arguments (an object schema).
    pub parameters: serde_json::Value,
}

/// A chat request. Only what Crimson sets is here; the node's defaults apply to the rest.
#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub tools: Vec<ToolSpec>,
    /// `"auto"`, `"none"`, `"required"`, or `{"type":"function","function":{"name":…}}`.
    pub tool_choice: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
}

/// What a streamed reply delivers.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// Text of the reply (answer and thinking together; see [`crate::ThinkSplitter`]).
    Delta(String),
    /// Why the model stopped: `stop`, `length`, …
    Finish(String),
    /// Token counts, near the end.
    Usage(Usage),
    /// A whole tool call (the node sends each call in one piece).
    ToolCall(ToolCall),
}

#[derive(Clone)]
pub struct Client {
    base: String,
    http: reqwest::Client,
}

impl Client {
    /// A client for the node at `base` (e.g. `http://127.0.0.1:8080`, no `/v1`).
    pub fn new(base: &str) -> Self {
        Self::with_key(base, None)
    }

    /// A client that sends `key` as a bearer token (for a server that needs an API key).
    pub fn with_key(base: &str, key: Option<&str>) -> Self {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(k) = key
            && let Ok(mut v) = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", k.trim()))
        {
            v.set_sensitive(true);
            headers.insert(reqwest::header::AUTHORIZATION, v);
        }
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("crimson/", env!("CARGO_PKG_VERSION")))
            .default_headers(headers)
            .build()
            .expect("HTTP client");
        Client { base: crate::discovery::normalise(base), http }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn unreachable(&self, e: reqwest::Error) -> ApiError {
        let mut reason = e.to_string();
        let mut src = std::error::Error::source(&e);
        while let Some(s) = src {
            reason = s.to_string();
            src = s.source();
        }
        ApiError::Unreachable { url: self.base.clone(), reason }
    }

    /// `GET /health`. A 503 is not an error: it is a node that is up but not serving.
    pub async fn health(&self) -> Result<Health, ApiError> {
        let r = self
            .http
            .get(format!("{}/health", self.base))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| self.unreachable(e))?;
        let status = r.status().as_u16();
        let body = r.text().await.map_err(|e| ApiError::Broken(e.to_string()))?;
        let mut h: Health = serde_json::from_str(&body)
            .map_err(|_| ApiError::Protocol(format!("/health answered {status}: {}", snippet(&body))))?;
        h.serving = status == 200;
        Ok(h)
    }

    /// `GET /v1/models`: the models the node (or the cluster behind a head) serves.
    pub async fn models(&self) -> Result<Vec<Model>, ApiError> {
        #[derive(Deserialize)]
        struct List {
            data: Vec<Model>,
        }
        let r = self
            .http
            .get(format!("{}/v1/models", self.base))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| self.unreachable(e))?;
        let status = r.status().as_u16();
        let body = r.text().await.map_err(|e| ApiError::Broken(e.to_string()))?;
        if status != 200 {
            return Err(server_error(status, &body));
        }
        let l: List = serde_json::from_str(&body).map_err(|e| ApiError::Protocol(format!("/v1/models: {e}")))?;
        Ok(l.data)
    }

    /// `POST /v1/embeddings`: one vector per input, in order.
    pub async fn embeddings(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>, ApiError> {
        #[derive(Deserialize)]
        struct Item {
            index: usize,
            embedding: Vec<f32>,
        }
        #[derive(Deserialize)]
        struct List {
            data: Vec<Item>,
        }
        let r = self
            .http
            .post(format!("{}/v1/embeddings", self.base))
            .json(&serde_json::json!({"model": model, "input": inputs}))
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .map_err(|e| self.unreachable(e))?;
        let status = r.status().as_u16();
        let body = r.text().await.map_err(|e| ApiError::Broken(e.to_string()))?;
        if status != 200 {
            return Err(server_error(status, &body));
        }
        let mut l: List =
            serde_json::from_str(&body).map_err(|e| ApiError::Protocol(format!("/v1/embeddings: {e}")))?;
        if l.data.len() != inputs.len() {
            return Err(ApiError::Protocol(format!(
                "/v1/embeddings returned {} vectors for {} inputs",
                l.data.len(),
                inputs.len()
            )));
        }
        l.data.sort_by_key(|i| i.index);
        Ok(l.data.into_iter().map(|i| i.embedding).collect())
    }

    /// Starts a streamed chat completion. Returns once the node has accepted the request (an error
    /// such as an unknown model comes back here, not from the stream).
    pub async fn chat(&self, req: &ChatRequest) -> Result<ChatStream, ApiError> {
        let messages: Vec<serde_json::Value> = req.messages.iter().map(Message::wire).collect();
        let mut body = serde_json::json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if !req.tools.is_empty() {
            body["tools"] = req
                .tools
                .iter()
                .map(|t| {
                    serde_json::json!({"type": "function", "function": {
                        "name": t.name, "description": t.description, "parameters": t.parameters}})
                })
                .collect();
        }
        if let Some(c) = &req.tool_choice {
            body["tool_choice"] = c.clone();
        }
        if let Some(t) = req.temperature {
            body["temperature"] = t.into();
        }
        if let Some(m) = req.max_tokens {
            body["max_tokens"] = m.into();
        }
        let r = self
            .http
            .post(format!("{}/v1/chat/completions", self.base))
            .json(&body)
            .send()
            .await
            .map_err(|e| self.unreachable(e))?;
        let status = r.status().as_u16();
        if status == 429 {
            let retry_after = r
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            let body = r.text().await.unwrap_or_default();
            return Err(ApiError::Busy { message: server_error(status, &body).to_string(), retry_after });
        }
        if status != 200 {
            let body = r.text().await.unwrap_or_default();
            return Err(server_error(status, &body));
        }
        Ok(ChatStream { bytes: Box::pin(r.bytes_stream()), sse: SseParser::new(), pending: Vec::new(), done: false })
    }
}

type ByteStream = std::pin::Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>;

/// A reply as it streams. Drop it to stop the reply.
pub struct ChatStream {
    bytes: ByteStream,
    sse: SseParser,
    pending: Vec<ChatEvent>,
    done: bool,
}

impl ChatStream {
    /// The next event; `None` at the end of the reply.
    pub async fn next(&mut self) -> Option<Result<ChatEvent, ApiError>> {
        loop {
            if !self.pending.is_empty() {
                return Some(Ok(self.pending.remove(0)));
            }
            if self.done {
                return None;
            }
            let datas = match self.bytes.next().await {
                Some(Ok(b)) => self.sse.push(&b),
                Some(Err(e)) => {
                    self.done = true;
                    return Some(Err(ApiError::Broken(e.to_string())));
                }
                None => {
                    self.done = true;
                    match self.sse.finish() {
                        Some(d) => vec![d],
                        None => return None,
                    }
                }
            };
            for d in datas {
                if d == "[DONE]" {
                    self.done = true;
                    break;
                }
                match chunk_events(&d) {
                    Ok(evs) => self.pending.extend(evs),
                    Err(e) => {
                        self.done = true;
                        self.pending.clear();
                        return Some(Err(e));
                    }
                }
            }
        }
    }
}

/// The events in one `data:` payload of a chat stream.
fn chunk_events(data: &str) -> Result<Vec<ChatEvent>, ApiError> {
    let v: serde_json::Value =
        serde_json::from_str(data).map_err(|_| ApiError::Protocol(format!("not JSON: {}", snippet(data))))?;
    if let Some(e) = v.get("error") {
        return Err(error_from(500, e));
    }
    let mut out = Vec::new();
    if let Some(choice) = v.get("choices").and_then(|c| c.get(0)) {
        if let Some(t) = choice.pointer("/delta/content").and_then(|c| c.as_str())
            && !t.is_empty()
        {
            out.push(ChatEvent::Delta(t.to_string()));
        }
        if let Some(calls) = choice.pointer("/delta/tool_calls").and_then(|c| c.as_array()) {
            for c in calls {
                let name = c.pointer("/function/name").and_then(|n| n.as_str()).unwrap_or_default();
                // Arguments are JSON text; accept an object too.
                let arguments = match c.pointer("/function/arguments") {
                    Some(serde_json::Value::String(a)) => a.clone(),
                    Some(v) if !v.is_null() => v.to_string(),
                    _ => "{}".to_string(),
                };
                let id = c.get("id").and_then(|i| i.as_str()).map(str::to_string);
                out.push(ChatEvent::ToolCall(ToolCall {
                    id: id.unwrap_or_else(|| format!("call_{}", out.len())),
                    name: name.to_string(),
                    arguments,
                }));
            }
        }
        if let Some(f) = choice.get("finish_reason").and_then(|f| f.as_str()) {
            out.push(ChatEvent::Finish(f.to_string()));
        }
    }
    if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
        let u: Usage = serde_json::from_value(u.clone()).unwrap_or_default();
        out.push(ChatEvent::Usage(u));
    }
    Ok(out)
}

/// An error body (`{"error": {...}}`) as an [`ApiError`].
fn server_error(status: u16, body: &str) -> ApiError {
    match serde_json::from_str::<serde_json::Value>(body).ok().and_then(|v| v.get("error").cloned()) {
        Some(e) => error_from(status, &e),
        None => ApiError::Server {
            status,
            message: format!("the Saarlet node answered {status}: {}", snippet(body)),
            param: None,
            code: None,
        },
    }
}

fn error_from(status: u16, e: &serde_json::Value) -> ApiError {
    let s = |k: &str| e.get(k).and_then(|v| v.as_str()).map(str::to_string);
    ApiError::Server {
        status,
        message: s("message").unwrap_or_else(|| e.to_string()),
        param: s("param"),
        code: s("code"),
    }
}

fn snippet(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(200) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_shapes() {
        let first = r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":"","refusal":null},"finish_reason":null}],"usage":null}"#;
        assert_eq!(chunk_events(first).unwrap(), vec![]);
        let text = r#"{"choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":null}]}"#;
        assert_eq!(chunk_events(text).unwrap(), vec![ChatEvent::Delta("Hi".into())]);
        let fin = r#"{"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}"#;
        assert_eq!(chunk_events(fin).unwrap(), vec![ChatEvent::Finish("length".into())]);
        let usage = r#"{"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":7,"total_tokens":12}}"#;
        assert_eq!(
            chunk_events(usage).unwrap(),
            vec![ChatEvent::Usage(Usage { prompt_tokens: 5, completion_tokens: 7 })]
        );
    }

    #[test]
    fn tool_calls_and_their_wire_form() {
        let chunk = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a.rs\"}"}}]},"finish_reason":null}]}"#;
        let call = ToolCall { id: "call_1".into(), name: "read_file".into(), arguments: r#"{"path":"a.rs"}"#.into() };
        assert_eq!(chunk_events(chunk).unwrap(), vec![ChatEvent::ToolCall(call.clone())]);

        let asked = Message { tool_calls: vec![call], ..Message::new(Role::Assistant, "") };
        assert_eq!(
            asked.wire(),
            serde_json::json!({"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function",
                "function":{"name":"read_file","arguments":"{\"path\":\"a.rs\"}"}}]})
        );
        assert_eq!(
            Message::tool_result("call_1", "fn main() {}").wire(),
            serde_json::json!({"role":"tool","content":"fn main() {}","tool_call_id":"call_1"})
        );
        // The session form round-trips.
        let s = serde_json::to_string(&asked).unwrap();
        assert_eq!(serde_json::from_str::<Message>(&s).unwrap(), asked);
    }

    #[test]
    fn errors_read_as_the_node_wrote_them() {
        let e = server_error(
            400,
            r#"{"error":{"message":"prompt: this model is an embedding model","type":"invalid_request_error","param":"prompt","code":"invalid_request"}}"#,
        );
        assert_eq!(e.to_string(), "prompt: this model is an embedding model");
        assert!(matches!(e, ApiError::Server { status: 400, param: Some(ref p), .. } if p == "prompt"));
        let e = server_error(502, "<html>bad gateway</html>");
        assert_eq!(e.to_string(), "the Saarlet node answered 502: <html>bad gateway</html>");
        assert!(chunk_events(r#"{"error":{"message":"engine failed"}}"#).unwrap_err().to_string() == "engine failed");
    }
}

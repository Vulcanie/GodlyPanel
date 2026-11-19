//! The loopback calls the mod routes make to the process engine's internal API: the per-server lease (Node's `runOperation`
//! under `GP_PROCESS_OWNER=rust`) and the "has it really stopped" check (Node's `isFullyStopped`). Same routes, same key and
//! same port as Node's `processClient.js`.

use std::time::Duration;

use axum::body::Bytes;
use axum::http::{header, Method, Request};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

/// How often a held lease is renewed. The daemon lets go of one that goes unrenewed for a minute.
pub const RENEW_EVERY: Duration = Duration::from_secs(20);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// What the engine answered when a call did not succeed.
#[derive(Debug)]
pub enum EngineError {
    /// No answer at all (the engine is not running, or the port is wrong).
    Unreachable(String),
    /// The engine answered with a failure: its status, and the JSON body it sent (with `error`, `code` and `op` when given).
    Refused { status: u16, body: Value },
}

/// A client for the internal API on loopback.
#[derive(Clone)]
pub struct Engine {
    base: String,
    key: String,
    client: Client<HttpConnector, Full<Bytes>>,
}

impl Engine {
    /// The engine at `127.0.0.1:port` (`GP_INTERNAL_PORT`, default 8767), authenticated with the shared proxy key.
    pub fn new(port: u16, key: &str) -> Engine {
        let client = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        Engine {
            base: format!("http://127.0.0.1:{port}"),
            key: key.to_owned(),
            client,
        }
    }

    /// Calls one internal route. A success gives the JSON body (an empty object when there is none).
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, EngineError> {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            .header("x-gp-proxy-key", self.key.as_str());
        let payload = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Bytes::from(value.to_string())
            }
            None => Bytes::new(),
        };
        let request = builder
            .body(Full::new(payload))
            .map_err(|e| EngineError::Unreachable(e.to_string()))?;
        let answer = tokio::time::timeout(CALL_TIMEOUT, self.client.request(request))
            .await
            .map_err(|_| EngineError::Unreachable("the call timed out".to_owned()))?
            .map_err(|e| EngineError::Unreachable(e.to_string()))?;
        let status = answer.status().as_u16();
        let bytes = answer
            .into_body()
            .collect()
            .await
            .map_err(|e| EngineError::Unreachable(e.to_string()))?
            .to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        if (200..300).contains(&status) {
            Ok(json)
        } else {
            Err(EngineError::Refused { status, body: json })
        }
    }

    /// Takes the server's lease for `op` without waiting. A busy server is a 409 `server_busy`, as Node says.
    pub async fn acquire(&self, server: &str, op: &str) -> Result<String, EngineError> {
        let body = self
            .call(
                Method::POST,
                "/internal/ops/acquire",
                Some(json!({ "name": server, "op": op, "wait": 0 })),
            )
            .await?;
        body.get("token")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| EngineError::Unreachable("the engine gave no lease".to_owned()))
    }

    /// Gives a lease back. A failure here is not reported: the engine lets go of an unrenewed lease on its own.
    pub async fn release(&self, token: &str) {
        let _ = self
            .call(
                Method::POST,
                "/internal/ops/release",
                Some(json!({ "token": token })),
            )
            .await;
    }

    /// Renews a lease once. Used on a timer while the work runs.
    pub async fn renew(&self, token: &str) {
        let _ = self
            .call(
                Method::POST,
                "/internal/ops/renew",
                Some(json!({ "token": token })),
            )
            .await;
    }

    /// Whether the server has really finished stopping.
    pub async fn fully_stopped(&self, server: &str) -> Result<bool, EngineError> {
        let path = format!("/internal/process/{}/state", encode_segment(server));
        let body = self.call(Method::GET, &path, None).await?;
        Ok(body
            .get("fullyStopped")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }
}

/// `encodeURIComponent` for one path segment.
pub fn encode_segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(char::from(byte)),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn segments_are_encoded_like_encode_uri_component() {
        assert_eq!(encode_segment("Conan Mods"), "Conan%20Mods");
        assert_eq!(encode_segment("a/b?c"), "a%2Fb%3Fc");
        assert_eq!(encode_segment("plain-name_1.2"), "plain-name_1.2");
    }
}

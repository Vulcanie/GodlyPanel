//! Calls Node's own API over loopback as the daemon's system identity (ADR-013). The headers are the ones the proxy adds for a
//! signed-in person (`x-gp-identity`, `x-gp-proxy-key`), so Node's trusted-proxy check accepts them; Node only honours them
//! for this machine and the install's key.

use axum::body::Bytes;
use axum::http::Method;
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

use crate::content::ContentHost;

/// The id Node sees for the daemon's own calls. Node lets only this identity ask for the pre-update backup and waited
/// restores (`SYSTEM_ACTOR_ID` in routes/operations.js).
pub const SYSTEM_ACTOR_ID: &str = "godlypanel-system";

/// Makes one call to Node. Answers with Node's status and its JSON body (`null` when the body is not JSON); an error is a
/// message for the caller, when Node cannot be reached at all.
pub async fn call(
    host: &ContentHost,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<(u16, Value), String> {
    let upstream = host
        .upstream
        .get()
        .copied()
        .ok_or_else(|| "The Node app's address is not known yet.".to_string())?;
    let identity = json!({
        "id": SYSTEM_ACTOR_ID,
        "username": "GodlyPanel",
        "role": "admin",
        "servers": null,
        "serverRoles": null,
        "sid": null,
    })
    .to_string();
    let builder = axum::http::Request::builder()
        .method(method)
        .uri(format!("http://{upstream}{path}"))
        .header("x-gp-identity", identity)
        .header("x-gp-proxy-key", host.state.secrets.proxy_key.to_string());
    let req = match body {
        Some(value) => builder
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(value.to_string()))),
        None => builder.body(Full::new(Bytes::new())),
    }
    .map_err(|e| e.to_string())?;
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let res = client
        .request(req)
        .await
        .map_err(|e| format!("The panel backend is not reachable: {e}"))?;
    let status = res.status().as_u16();
    let bytes = res
        .into_body()
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

/// A server name as one URL path segment.
pub fn segment(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Node's error text for a failed call: its `error`, else a line that names the status.
pub fn error_text(status: u16, body: &Value) -> String {
    body.get("error").and_then(Value::as_str).map_or_else(
        || format!("The panel backend answered {status}."),
        str::to_string,
    )
}

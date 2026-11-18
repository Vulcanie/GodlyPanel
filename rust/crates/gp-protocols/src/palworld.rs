//! Palworld's built-in REST API (plain HTTP, port 8212 by default).
//!
//! The API uses HTTP Basic auth with the user "admin" and the server's admin
//! password. We read three endpoints: `/info` (the name), `/players` (the names)
//! and `/metrics` (the player count and the maximum). gamedig also reads
//! `/settings`; the panel does not use that, so it is skipped. HTTPS is not
//! supported, because the server's API is plain HTTP.

use std::io;
use std::time::{Duration, Instant};

use base64::Engine;
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::{header, Method, Request};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::Value;

use crate::QueryState;

const ADMIN_USER: &str = "admin";
/// Largest API reply we read. The player list is the only long one, and it is far smaller than this.
const MAX_BODY: usize = 1 << 20;

/// Reads a Palworld server's name, player names and counts through its REST API.
/// `admin_password` is the server's admin (RCON) password. `timeout` covers all three requests.
pub async fn query(
    host: &str,
    port: u16,
    admin_password: &str,
    timeout: Duration,
) -> io::Result<QueryState> {
    match tokio::time::timeout(timeout, query_inner(host, port, admin_password)).await {
        Ok(result) => result,
        Err(_elapsed) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "no REST reply in time",
        )),
    }
}

async fn query_inner(host: &str, port: u16, admin_password: &str) -> io::Result<QueryState> {
    let client: Client<HttpConnector, Empty<Bytes>> =
        Client::builder(TokioExecutor::new()).build_http();
    let auth = basic_auth(ADMIN_USER, admin_password);

    let started = Instant::now();
    let info = get_body(&client, &endpoint_url(host, port, "info"), &auth).await?;
    let ping_ms = elapsed_ms(started);
    let players = get_body(&client, &endpoint_url(host, port, "players"), &auth).await?;
    let metrics = get_body(&client, &endpoint_url(host, port, "metrics"), &auth).await?;

    let name = parse_info(&info)?;
    let names = parse_players(&players)?;
    let (player_count, max_players) = parse_metrics(&metrics)?;
    Ok(QueryState {
        name,
        max_players,
        players: names,
        player_count,
        ping_ms,
    })
}

/// Sends one GET with the Basic auth header and returns the body if the status is 2xx.
/// A wrong password comes back as 401, which becomes an error here.
async fn get_body(
    client: &Client<HttpConnector, Empty<Bytes>>,
    url: &str,
    auth: &str,
) -> io::Result<Bytes> {
    let request = Request::builder()
        .method(Method::GET)
        .uri(url)
        .header(header::AUTHORIZATION, auth)
        .header(header::ACCEPT, "application/json")
        .body(Empty::<Bytes>::new())
        .map_err(io::Error::other)?;
    let response = client.request(request).await.map_err(io::Error::other)?;
    let status = response.status();
    if !status.is_success() {
        return Err(io::Error::other(format!("palworld API answered {status}")));
    }
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(io::Error::other)?
        .to_bytes();
    if body.len() > MAX_BODY {
        return Err(io::Error::other("palworld API reply is too large"));
    }
    Ok(body)
}

/// The `Authorization` header value for HTTP Basic auth.
fn basic_auth(user: &str, password: &str) -> String {
    let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    format!("Basic {token}")
}

/// The URL for one endpoint. An IPv6 address has to be in square brackets inside a URL.
fn endpoint_url(host: &str, port: u16, endpoint: &str) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    format!("http://{host}:{port}/v1/api/{endpoint}")
}

/// The server name from `/info`. A missing name becomes an empty string.
fn parse_info(body: &[u8]) -> io::Result<String> {
    let json = parse_json(body)?;
    Ok(json
        .get("servername")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string())
}

/// The player names from `/players`. Blank names are left out here; the count comes from `/metrics`.
fn parse_players(body: &[u8]) -> io::Result<Vec<String>> {
    let json = parse_json(body)?;
    let list = json
        .get("players")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("players reply has no list"))?;
    Ok(list
        .iter()
        .filter_map(|player| player.get("name").and_then(Value::as_str))
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect())
}

/// The current and maximum player counts from `/metrics`. Both are required.
fn parse_metrics(body: &[u8]) -> io::Result<(u32, u32)> {
    let json = parse_json(body)?;
    let current = count_field(&json, "currentplayernum")?;
    let max = count_field(&json, "maxplayernum")?;
    Ok((current, max))
}

fn count_field(json: &Value, key: &str) -> io::Result<u32> {
    json.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| invalid("metrics reply is missing a count"))
}

fn parse_json(body: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn elapsed_ms(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A minimal HTTP/1.1 reply. The connection is closed after it.
    fn http_reply(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// Reads the request head (up to the blank line). Returns it as text.
    async fn read_head(stream: &mut tokio::net::TcpStream) -> String {
        let mut data = Vec::new();
        let mut chunk = [0u8; 1024];
        while !data.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => data.extend_from_slice(&chunk[..n]),
            }
        }
        String::from_utf8_lossy(&data).into_owned()
    }

    /// A fake REST server. `handler` gets the request path and whether the Basic auth was right.
    async fn spawn_http<F>(password: &'static str, handler: F) -> u16
    where
        F: Fn(&str, bool) -> String + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = std::sync::Arc::new(handler);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let handler = handler.clone();
                tokio::spawn(async move {
                    let head = read_head(&mut stream).await;
                    let expected = basic_auth(ADMIN_USER, password);
                    let authorized = head
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                        .and_then(|line| line.split_once(':'))
                        .is_some_and(|(_, value)| value.trim() == expected);
                    let path = head
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("");
                    let reply = (*handler)(path, authorized);
                    let _ = stream.write_all(reply.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        port
    }

    /// Accepts connections and never answers them.
    async fn silent_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        port
    }

    #[test]
    fn basic_auth_is_user_colon_password_in_base64() {
        assert_eq!(basic_auth("admin", "secret"), "Basic YWRtaW46c2VjcmV0");
    }

    #[test]
    fn ipv6_hosts_are_bracketed_in_the_url() {
        assert_eq!(
            endpoint_url("::1", 8212, "info"),
            "http://[::1]:8212/v1/api/info"
        );
        assert_eq!(
            endpoint_url("192.0.2.1", 8212, "metrics"),
            "http://192.0.2.1:8212/v1/api/metrics"
        );
    }

    #[test]
    fn parses_info_name() {
        assert_eq!(
            parse_info(br#"{"servername":"Pal Land","version":"0.4"}"#).unwrap(),
            "Pal Land"
        );
        assert_eq!(parse_info(b"{}").unwrap(), "");
    }

    #[test]
    fn player_names_skip_blank_entries() {
        let names =
            parse_players(br#"{"players":[{"name":"ash"},{"name":""},{"name":"misty"}]}"#).unwrap();
        assert_eq!(names, vec!["ash", "misty"]);
    }

    #[test]
    fn players_without_a_list_is_an_error() {
        assert!(parse_players(b"{}").is_err());
    }

    #[test]
    fn metrics_give_count_and_max() {
        assert_eq!(
            parse_metrics(br#"{"currentplayernum":2,"maxplayernum":32}"#).unwrap(),
            (2, 32)
        );
        assert!(parse_metrics(br#"{"currentplayernum":2}"#).is_err());
    }

    #[test]
    fn non_json_is_an_error() {
        assert!(parse_info(b"not json").is_err());
        assert!(parse_metrics(b"<html>").is_err());
    }

    #[tokio::test]
    async fn queries_the_rest_api_with_basic_auth() {
        let port = spawn_http("secret", |path, authorized| {
            if !authorized {
                return http_reply("401 Unauthorized", "");
            }
            match path {
                "/v1/api/info" => {
                    http_reply("200 OK", r#"{"servername":"Pal Land","version":"0.4"}"#)
                }
                "/v1/api/players" => {
                    http_reply("200 OK", r#"{"players":[{"name":"ash"},{"name":""}]}"#)
                }
                "/v1/api/metrics" => {
                    http_reply("200 OK", r#"{"currentplayernum":2,"maxplayernum":32}"#)
                }
                _ => http_reply("404 Not Found", ""),
            }
        })
        .await;
        let state = query("127.0.0.1", port, "secret", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(state.name, "Pal Land");
        assert_eq!(state.player_count, 2);
        assert_eq!(state.max_players, 32);
        assert_eq!(state.players, vec!["ash".to_string()]);
    }

    #[tokio::test]
    async fn wrong_password_is_an_error() {
        let port = spawn_http("secret", |_, authorized| {
            if authorized {
                http_reply("200 OK", "{}")
            } else {
                http_reply("401 Unauthorized", "")
            }
        })
        .await;
        assert!(query("127.0.0.1", port, "wrong", Duration::from_secs(2))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn garbage_body_is_an_error_not_a_panic() {
        let port = spawn_http("secret", |_, _| http_reply("200 OK", "not json at all")).await;
        assert!(query("127.0.0.1", port, "secret", Duration::from_secs(2))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        let port = silent_server().await;
        let err = query("127.0.0.1", port, "secret", Duration::from_millis(200))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}

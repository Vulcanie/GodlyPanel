//! Minecraft (Java edition) Server List Ping over TCP.
//!
//! This is the same status request server lists use: send a handshake that says
//! "I want the status", send an empty status request, then read back one JSON
//! packet. Packets are framed as VarInt length + body, and numbers inside a
//! packet are VarInts too.
//!
//! Not done: the Bedrock (UDP) query and the old GS4 / RakNet pings that gamedig
//! can fall back to. Java servers answer the status request, so those are skipped.

use std::io;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::QueryState;

const PACKET_ID_HANDSHAKE: i32 = 0x00;
/// The status request and the status response both use packet id 0x00.
const PACKET_ID_STATUS: i32 = 0x00;
/// Handshake "next state": 1 asks for the status (2 would start a login).
const NEXT_STATE_STATUS: i32 = 1;
/// Sent in the handshake. Servers answer the status request whatever number arrives,
/// so an old, widely known number is used.
const PROTOCOL_VERSION: i32 = 47;
/// Largest packet we accept. A bad server must not make us allocate without limit.
const MAX_PACKET: usize = 1 << 20;
/// Minecraft colour codes are this character followed by one more character.
const COLOR_MARK: char = '\u{a7}';

/// Asks a Java server for its status (name, player counts, a sample of names).
/// `timeout` covers the whole exchange, connect included.
pub async fn query(host: &str, port: u16, timeout: Duration) -> io::Result<QueryState> {
    match tokio::time::timeout(timeout, query_inner(host, port)).await {
        Ok(result) => result,
        Err(_elapsed) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "no status reply in time",
        )),
    }
}

async fn query_inner(host: &str, port: u16) -> io::Result<QueryState> {
    let mut stream = TcpStream::connect((host, port)).await?;
    let mut request = handshake_packet(host, port);
    request.extend_from_slice(&status_request_packet());

    let started = Instant::now();
    // Both packets go out in one write. The server reads the handshake first, then the status request.
    stream.write_all(&request).await?;
    let frame = read_frame(&mut stream).await?;
    let ping_ms = elapsed_ms(started);

    let json = parse_status_frame(&frame)?;
    let mut state = status_to_state(&json)?;
    state.ping_ms = ping_ms;
    Ok(state)
}

/// The handshake packet, already framed.
fn handshake_packet(host: &str, port: u16) -> Vec<u8> {
    let mut body = Vec::new();
    write_varint(PACKET_ID_HANDSHAKE, &mut body);
    write_varint(PROTOCOL_VERSION, &mut body);
    write_string(host, &mut body);
    body.extend_from_slice(&port.to_be_bytes());
    write_varint(NEXT_STATE_STATUS, &mut body);
    frame(body)
}

/// The status request packet: an id and nothing else. Already framed.
fn status_request_packet() -> Vec<u8> {
    let mut body = Vec::new();
    write_varint(PACKET_ID_STATUS, &mut body);
    frame(body)
}

/// Puts the VarInt length in front of a packet body.
fn frame(body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 5);
    write_varint(i32::try_from(body.len()).unwrap_or(i32::MAX), &mut out);
    out.extend_from_slice(&body);
    out
}

fn write_string(text: &str, out: &mut Vec<u8>) {
    write_varint(i32::try_from(text.len()).unwrap_or(i32::MAX), out);
    out.extend_from_slice(text.as_bytes());
}

/// Writes a VarInt: seven bits per byte, low bits first, top bit set when more bytes follow.
fn write_varint(value: i32, out: &mut Vec<u8>) {
    // Negative numbers are written as their 32-bit pattern, which takes the full five bytes.
    let mut rest = value as u32;
    loop {
        let byte = (rest & 0x7F) as u8;
        rest >>= 7;
        if rest == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Reads a VarInt from the start of `buf`. Returns the value and how many bytes it used.
fn read_varint(buf: &[u8]) -> io::Result<(i32, usize)> {
    let mut value: u32 = 0;
    for (index, byte) in buf.iter().enumerate() {
        // A VarInt is at most five bytes. A sixth byte means the packet is not a VarInt.
        if index >= 5 {
            break;
        }
        value |= u32::from(byte & 0x7F) << (7 * index);
        if (byte & 0x80) == 0 {
            // Reinterpret the 32-bit pattern as signed, the way the protocol does.
            return Ok((value as i32, index + 1));
        }
    }
    Err(invalid("not a valid VarInt"))
}

/// Reads a VarInt and returns it with the bytes after it.
fn split_varint(buf: &[u8]) -> io::Result<(i32, &[u8])> {
    let (value, used) = read_varint(buf)?;
    Ok((value, buf.get(used..).unwrap_or(&[])))
}

/// Reads one framed packet from the socket and returns its body.
async fn read_frame(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    // Read the length one byte at a time, since its size is not known up front.
    let mut length_bytes = Vec::with_capacity(5);
    loop {
        let byte = stream.read_u8().await?;
        length_bytes.push(byte);
        if (byte & 0x80) == 0 {
            break;
        }
        if length_bytes.len() >= 5 {
            return Err(invalid("packet length is not a VarInt"));
        }
    }
    let (length, _) = read_varint(&length_bytes)?;
    let length = usize::try_from(length).map_err(|_| invalid("negative packet length"))?;
    if length > MAX_PACKET {
        return Err(invalid("status packet is too large"));
    }
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).await?;
    Ok(body)
}

/// Pulls the JSON text out of a status reply body (packet id, then a length-prefixed string).
fn parse_status_frame(body: &[u8]) -> io::Result<Value> {
    let (id, rest) = split_varint(body)?;
    if id != PACKET_ID_STATUS {
        return Err(invalid("not a status reply"));
    }
    let (json_len, json) = split_varint(rest)?;
    let json_len = usize::try_from(json_len).map_err(|_| invalid("negative JSON length"))?;
    let text = json
        .get(..json_len)
        .ok_or_else(|| invalid("status JSON is cut short"))?;
    serde_json::from_slice(text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Turns the status JSON into a `QueryState`. Missing fields become empty or zero,
/// because servers differ in what they send. The ping is filled in by the caller.
fn status_to_state(json: &Value) -> io::Result<QueryState> {
    if !json.is_object() {
        return Err(invalid("status is not a JSON object"));
    }
    let name = clean_name(
        &json
            .get("description")
            .map(flatten_text)
            .unwrap_or_default(),
    );
    let players = json.get("players");
    // "online" is the real count. The "sample" list is only a few names and can be shorter.
    let names: Vec<String> = players
        .and_then(|p| p.get("sample"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|entry| entry.get("name").and_then(Value::as_str))
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(QueryState {
        name,
        max_players: count_field(players, "max"),
        players: names,
        player_count: count_field(players, "online"),
        ping_ms: 0,
    })
}

fn count_field(players: Option<&Value>, key: &str) -> u32 {
    players
        .and_then(|p| p.get(key))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

/// Flattens a chat component into plain text. The description can be a plain
/// string, or an object with "text" and an "extra" list of more pieces.
fn flatten_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().map(flatten_text).collect(),
        Value::Object(_) => {
            let mut out = value
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if let Some(extra) = value.get("extra") {
                out.push_str(&flatten_text(extra));
            }
            out
        }
        _ => String::new(),
    }
}

/// Removes colour codes and collapses runs of spaces, so the name reads cleanly on the dashboard.
fn clean_name(text: &str) -> String {
    let mut visible = String::new();
    let mut skip_next = false;
    for c in text.chars() {
        if skip_next {
            // This is the colour letter that follows the colour mark.
            skip_next = false;
        } else if c == COLOR_MARK {
            skip_next = true;
        } else {
            visible.push(c);
        }
    }
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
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
    use tokio::net::TcpListener;

    /// A framed status reply carrying the given JSON text.
    fn status_frame(json: &str) -> Vec<u8> {
        let mut body = Vec::new();
        write_varint(PACKET_ID_STATUS, &mut body);
        write_string(json, &mut body);
        frame(body)
    }

    const SAMPLE_JSON: &str = r#"{
        "description": {"text": "Hi ", "extra": [{"text": "§aThere"}, {"text": "  friends"}]},
        "players": {"max": 20, "online": 3, "sample": [{"name": "steve", "id": "x"}, {"name": "", "id": "y"}]},
        "version": {"name": "1.21", "protocol": 767}
    }"#;

    /// Accepts one connection, reads the client's request, answers with `reply`, then closes.
    async fn fake_status_server(reply: Vec<u8>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut request = vec![0u8; 512];
            let _ = stream.read(&mut request).await;
            let _ = stream.write_all(&reply).await;
            let _ = stream.shutdown().await;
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
    fn varints_round_trip() {
        for value in [0, 1, 127, 128, 300, 25_565, i32::MAX, -1, i32::MIN] {
            let mut out = Vec::new();
            write_varint(value, &mut out);
            let (decoded, used) = read_varint(&out).unwrap();
            assert_eq!(decoded, value);
            assert_eq!(used, out.len());
        }
    }

    #[test]
    fn known_varint_bytes() {
        let mut out = Vec::new();
        write_varint(300, &mut out);
        assert_eq!(out, vec![0xAC, 0x02]);
    }

    #[test]
    fn truncated_or_endless_varints_are_errors() {
        assert!(read_varint(&[0x80]).is_err());
        assert!(read_varint(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x01]).is_err());
        assert!(read_varint(&[]).is_err());
    }

    #[test]
    fn handshake_is_framed_and_ends_with_port_and_next_state() {
        let packet = handshake_packet("example.test", 25_565);
        let (length, body) = split_varint(&packet).unwrap();
        assert_eq!(usize::try_from(length).unwrap(), body.len());
        assert!(body.ends_with(&[0x63, 0xDD, 0x01]));
    }

    #[test]
    fn parses_status_json_into_state() {
        let frame = status_frame(SAMPLE_JSON);
        let body = split_varint(&frame).unwrap().1;
        let json = parse_status_frame(body).unwrap();
        let state = status_to_state(&json).unwrap();
        assert_eq!(state.name, "Hi There friends");
        assert_eq!(state.max_players, 20);
        assert_eq!(state.player_count, 3);
        assert_eq!(state.players, vec!["steve".to_string()]);
    }

    #[test]
    fn colour_codes_and_spacing_are_cleaned() {
        assert_eq!(clean_name("§l Big   §cServer "), "Big Server");
    }

    #[test]
    fn non_object_status_is_an_error() {
        assert!(status_to_state(&serde_json::json!(42)).is_err());
    }

    #[test]
    fn garbage_status_frames_are_errors() {
        assert!(parse_status_frame(&[]).is_err());
        assert!(parse_status_frame(&[0x00, 0x05, b'x']).is_err());
        // right id, JSON length that runs past the end of the packet
        assert!(parse_status_frame(&[0x00, 0x09, b'{']).is_err());
    }

    #[tokio::test]
    async fn queries_a_status_server() {
        let port = fake_status_server(status_frame(SAMPLE_JSON)).await;
        let state = query("127.0.0.1", port, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(state.name, "Hi There friends");
        assert_eq!(state.max_players, 20);
        assert_eq!(state.player_count, 3);
        assert_eq!(state.players, vec!["steve".to_string()]);
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        let port = silent_server().await;
        let err = query("127.0.0.1", port, Duration::from_millis(200))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn garbage_reply_is_an_error_not_a_panic() {
        // A frame that claims 2 bytes of body, which are not a VarInt.
        let port = fake_status_server(vec![0x02, 0xFF, 0xFF]).await;
        assert!(query("127.0.0.1", port, Duration::from_secs(2))
            .await
            .is_err());

        // A well-framed reply whose JSON is broken.
        let port = fake_status_server(status_frame("{{{")).await;
        assert!(query("127.0.0.1", port, Duration::from_secs(2))
            .await
            .is_err());
    }
}

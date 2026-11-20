//! S9 hardening (ADR-008): a game server is untrusted input. Each client talks to a local server that answers with crafted
//! and pseudo-random bytes. The rule: every query returns (a value or an error) within its time limit and never panics.

use std::time::{Duration, Instant};

use gp_protocols::rcon::{Dialect, Rcon, RconConfig};
use gp_protocols::{a2s, palworld, slp};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

const LIMIT: Duration = Duration::from_millis(700);
/// The test itself may take a little more than the limit, never several times it.
const SLACK: Duration = Duration::from_secs(4);

/// A small deterministic generator, so a failure repeats.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next() >> 24) as u8).collect()
    }
}

/// Replies worth trying: edge sizes, lengths that lie, truncation, and noise.
fn replies(seed: u64) -> Vec<Vec<u8>> {
    let mut rng = Rng(seed);
    let mut out: Vec<Vec<u8>> = vec![
        vec![],
        vec![0],
        vec![0xff; 4],
        vec![0xff, 0xff, 0xff, 0xff, 0x49],
        vec![0xff, 0xff, 0xff, 0xff, 0x41, 1, 2, 3, 4],
        vec![0xff, 0xff, 0xff, 0xff, 0x44, 0xff],
        // A Minecraft status frame whose length claims far more than is sent.
        vec![0xff, 0xff, 0xff, 0xff, 0x0f, 0x00, 0x7f],
        vec![0x80; 12],
        // An RCON size field of i32::MAX, and a negative one.
        vec![0xff, 0xff, 0xff, 0x7f, 0, 0, 0, 0, 2, 0, 0, 0],
        vec![0xf6, 0xff, 0xff, 0xff, 0, 0, 0, 0],
        b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999\r\n\r\n{".to_vec(),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffff\r\n".to_vec(),
        b"{\"players\":[{\"name\":1}],\"servername\":[]}".to_vec(),
    ];
    for len in [1, 2, 3, 5, 9, 17, 64, 255, 1024, 5000] {
        out.push(rng.bytes(len));
    }
    out
}

#[tokio::test]
async fn a2s_survives_hostile_udp_replies() {
    for seed in 1..=3u64 {
        for reply in replies(seed) {
            let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let port = server.local_addr().unwrap().port();
            let handle = tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                // Answer every datagram it gets, a few times, so a challenge round is also covered.
                for _ in 0..4 {
                    let Ok(Ok((_, from))) =
                        tokio::time::timeout(LIMIT, server.recv_from(&mut buf)).await
                    else {
                        return;
                    };
                    let _ = server.send_to(&reply, from).await;
                }
            });
            let started = Instant::now();
            let _ = a2s::query("127.0.0.1", port, LIMIT).await;
            assert!(started.elapsed() < SLACK, "a2s overran its limit");
            handle.abort();
        }
    }
}

#[tokio::test]
async fn slp_survives_hostile_tcp_replies() {
    for seed in 1..=3u64 {
        for reply in replies(seed) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = tokio::spawn(async move {
                if let Ok((mut socket, _)) = listener.accept().await {
                    let mut sink = [0u8; 512];
                    let _ = tokio::time::timeout(LIMIT, socket.read(&mut sink)).await;
                    let _ = socket.write_all(&reply).await;
                    tokio::time::sleep(LIMIT).await;
                }
            });
            let started = Instant::now();
            let _ = slp::query("127.0.0.1", port, LIMIT).await;
            assert!(started.elapsed() < SLACK, "slp overran its limit");
            handle.abort();
        }
    }
}

#[tokio::test]
async fn palworld_rest_survives_hostile_replies() {
    for seed in 1..=2u64 {
        for reply in replies(seed) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let mut sink = [0u8; 1024];
                    let _ = tokio::time::timeout(LIMIT, socket.read(&mut sink)).await;
                    let _ = socket.write_all(&reply).await;
                }
            });
            let started = Instant::now();
            let _ = palworld::query("127.0.0.1", port, "secret", LIMIT).await;
            assert!(started.elapsed() < SLACK, "palworld overran its limit");
            handle.abort();
        }
    }
}

#[tokio::test]
async fn rcon_survives_hostile_replies_in_both_dialects() {
    for dialect in [Dialect::Source, Dialect::Sequential] {
        for seed in 1..=3u64 {
            for reply in replies(seed) {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let handle = tokio::spawn(async move {
                    if let Ok((mut socket, _)) = listener.accept().await {
                        let mut sink = [0u8; 512];
                        // Answer the login, then each command, with the same bytes.
                        for _ in 0..3 {
                            let _ = tokio::time::timeout(LIMIT, socket.read(&mut sink)).await;
                            let _ = socket.write_all(&reply).await;
                        }
                        tokio::time::sleep(LIMIT).await;
                    }
                });
                let cfg = RconConfig {
                    host: "127.0.0.1".to_string(),
                    port,
                    password: "pw".to_string(),
                    dialect,
                    timeout: LIMIT,
                };
                let started = Instant::now();
                if let Ok(mut rcon) = Rcon::connect(&cfg).await {
                    let _ = rcon.send("status").await;
                }
                assert!(started.elapsed() < SLACK, "rcon overran its limit");
                handle.abort();
            }
        }
    }
}

#[tokio::test]
async fn rcon_does_not_wait_for_a_size_field_that_lies() {
    // The server claims a 16 MiB packet, sends 100 bytes and stalls: the client must time out.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut sink = [0u8; 512];
            let _ = socket.read(&mut sink).await;
            let mut frame = (16i32 * 1024 * 1024 - 1).to_le_bytes().to_vec();
            frame.extend_from_slice(&[0u8; 100]);
            let _ = socket.write_all(&frame).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let cfg = RconConfig {
        host: "127.0.0.1".to_string(),
        port,
        password: "pw".to_string(),
        dialect: Dialect::Source,
        timeout: LIMIT,
    };
    let started = Instant::now();
    let result = Rcon::connect(&cfg).await;
    assert!(result.is_err(), "a stalled login is not a login");
    assert!(started.elapsed() < SLACK);
    handle.abort();
}

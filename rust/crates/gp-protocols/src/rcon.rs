//! RCON client: the Rust port of `src/server/services/rconClient.js`.
//!
//! RCON is the password-protected console most game servers open on a TCP port.
//! Each message is a "packet": a little-endian i32 size, an i32 request id, an
//! i32 type, the text body and two NUL bytes. The size counts everything after
//! itself, so a packet with an empty body has size 10.
//!
//! Two dialects are supported, because games disagree about ids:
//!
//! * [`Dialect::Source`] matches each reply to its request by id, the way the
//!   Source engine and most games do. The first packet answering the command's
//!   id is the reply, as in the Node client's `rcon-client` package.
//! * [`Dialect::Sequential`] is for Conan Exiles and Palworld. Their replies
//!   carry the wrong ids (one less than the request), so standard matching never
//!   finds an answer and every command times out even when the game did the
//!   work. This dialect sends one command at a time and takes the next reply
//!   that arrives as the answer. That is all those games allow, and all the
//!   panel needs from them.

use std::future::Future;
use std::io;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// Packet type for "log in with this password".
const AUTH: i32 = 3;
/// Packet type for a command, and also for the game's reply to a login.
const EXEC: i32 = 2;
/// Largest packet we accept, counted the way the Node client counts it (the
/// size field's value, which excludes the 4 size bytes themselves).
const MAX_PACKET: usize = 16 * 1024 * 1024;

/// How a game matches its replies to the commands that caused them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// Replies carry the id of the request they answer.
    Source,
    /// Replies carry the wrong ids (Conan, Palworld): take the next reply as the answer.
    Sequential,
}

/// Where the game's RCON port is, the password, and how long to wait.
#[derive(Clone, Debug)]
pub struct RconConfig {
    pub host: String,
    pub port: u16,
    pub password: String,
    pub dialect: Dialect,
    /// Applies to connecting (including logging in) and to each send.
    pub timeout: Duration,
}

/// One decoded packet from the game.
struct Packet {
    id: i32,
    kind: i32,
    body: String,
}

/// An open, logged-in RCON connection.
pub struct Rcon {
    stream: TcpStream,
    /// Bytes read from the socket that do not form a whole packet yet.
    buf: Vec<u8>,
    /// Id given to the next request we send.
    next_id: i32,
    dialect: Dialect,
    timeout: Duration,
    /// Set once the game has closed the connection or sent something that is not RCON.
    closed: bool,
}

impl Rcon {
    /// Connect to the game and log in.
    ///
    /// A wrong password gives `io::ErrorKind::PermissionDenied` with a message
    /// telling the user to check the password in the panel.
    pub async fn connect(cfg: &RconConfig) -> io::Result<Rcon> {
        let connect = TcpStream::connect((cfg.host.as_str(), cfg.port));
        let stream = match timeout(cfg.timeout, connect).await {
            Ok(result) => result?,
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "RCON connect timed out",
                ))
            }
        };
        // Commands are short; without this the OS may wait to batch them up.
        stream.set_nodelay(true)?;

        let mut rcon = Rcon {
            stream,
            buf: Vec::new(),
            next_id: 1,
            dialect: cfg.dialect,
            timeout: cfg.timeout,
            closed: false,
        };
        // Login counts as part of connecting, so the same limit covers both.
        with_deadline(
            cfg.timeout,
            "RCON connect",
            rcon.authenticate(&cfg.password),
        )
        .await?;
        Ok(rcon)
    }

    /// Send one command and return the game's reply text.
    ///
    /// With [`Dialect::Source`], the first packet whose id matches the command is
    /// the reply. Packets with other ids are skipped. Only one packet is read per
    /// command, as the Node client does. Any further packets for that id are
    /// left on the socket and skipped by id later.
    ///
    /// With [`Dialect::Sequential`], the next packet from the game is the answer.
    /// If the game closes the connection while we wait, the reply is empty. Some
    /// commands, like `Shutdown`, end the game process rather than answering.
    pub async fn send(&mut self, command: &str) -> io::Result<String> {
        self.check_open()?;
        let limit = self.timeout;
        match self.dialect {
            Dialect::Source => with_deadline(limit, "RCON send", self.exec_source(command)).await,
            Dialect::Sequential => {
                with_deadline(limit, "RCON send", self.exec_sequential(command)).await
            }
        }
    }

    /// Send a command without waiting for a reply. Use this only for commands
    /// the game never answers, like Rust's `say`.
    ///
    /// Caution with [`Dialect::Sequential`]: if the game does answer anyway, that
    /// answer would be taken as the reply to the next command.
    pub async fn send_no_reply(&mut self, command: &str) -> io::Result<()> {
        self.check_open()?;
        let id = self.take_id();
        let limit = self.timeout;
        with_deadline(limit, "RCON send", self.write_packet(id, EXEC, command)).await
    }

    /// Refuse to send anything once the game has hung up.
    fn check_open(&self) -> io::Result<()> {
        if self.closed {
            return Err(closed_error());
        }
        Ok(())
    }

    /// Log in. The game answers with the auth response, and a wrong password
    /// is answered with id -1.
    async fn authenticate(&mut self, password: &str) -> io::Result<()> {
        let id = self.take_id();
        self.write_packet(id, AUTH, password).await?;
        match self.dialect {
            Dialect::Source => loop {
                let packet = self.next_packet().await?.ok_or_else(closed_error)?;
                if packet.id == -1 {
                    return Err(auth_failed());
                }
                // Some servers send an empty response packet before the real
                // auth response. Only the auth response with our id counts.
                if packet.kind == EXEC && packet.id == id {
                    return Ok(());
                }
            },
            Dialect::Sequential => {
                // Conan answers the login with id 0, so only the id -1 marker
                // is checked. Anything else counts as logged in.
                let packet = self.next_packet().await?.ok_or_else(closed_error)?;
                if packet.id == -1 {
                    return Err(auth_failed());
                }
                Ok(())
            }
        }
    }

    /// Source-dialect command: send it, then return the body of the first packet
    /// whose id matches. Packets with other ids are skipped.
    async fn exec_source(&mut self, command: &str) -> io::Result<String> {
        let id = self.take_id();
        self.write_packet(id, EXEC, command).await?;
        loop {
            let packet = self.next_packet().await?.ok_or_else(closed_error)?;
            if packet.id == id {
                return Ok(packet.body);
            }
            // Any other id answers a request we no longer wait for, so it is skipped.
        }
    }

    /// Sequential-dialect command: send it and take the next packet as the answer.
    async fn exec_sequential(&mut self, command: &str) -> io::Result<String> {
        let id = self.take_id();
        self.write_packet(id, EXEC, command).await?;
        match self.next_packet().await? {
            Some(packet) => Ok(packet.body),
            // The game closed the connection while we waited. "Shutdown" ends
            // the process instead of answering, so an empty reply is what the
            // Node client returns too.
            None => Ok(String::new()),
        }
    }

    fn take_id(&mut self) -> i32 {
        let id = self.next_id;
        // Ids never go back to 0 or below, which the game uses for other
        // purposes (-1 means a failed login).
        self.next_id = if self.next_id == i32::MAX {
            1
        } else {
            self.next_id + 1
        };
        id
    }

    async fn write_packet(&mut self, id: i32, kind: i32, body: &str) -> io::Result<()> {
        let bytes = encode(id, kind, body)?;
        self.stream.write_all(&bytes).await
    }

    /// Read the next whole packet. `Ok(None)` means the game closed the connection.
    ///
    /// Bytes are only ever appended to `self.buf` here, so this is safe to
    /// cancel when a timeout fires. Nothing is lost, and the next call picks
    /// up where this one stopped.
    async fn next_packet(&mut self) -> io::Result<Option<Packet>> {
        loop {
            if self.buf.len() >= 4 {
                let length = le_i32(&self.buf, 0);
                // A packet is at least its id, type and two NULs. Anything else
                // is not RCON, and waiting for it would hang forever. A huge
                // length would make us buffer forever. Both get the same
                // treatment as the Node client: refuse and drop the connection.
                if length < 10 || length as usize > MAX_PACKET {
                    self.closed = true;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "The game answered with something that isn't RCON.",
                    ));
                }
                let total = 4 + length as usize;
                if self.buf.len() >= total {
                    let id = le_i32(&self.buf, 4);
                    let kind = le_i32(&self.buf, 8);
                    // The body runs from byte 12 up to the two trailing NULs.
                    let body = String::from_utf8_lossy(&self.buf[12..total - 2]).into_owned();
                    self.buf.drain(..total);
                    return Ok(Some(Packet { id, kind, body }));
                }
            }
            let read = self.stream.read_buf(&mut self.buf).await?;
            if read == 0 {
                self.closed = true;
                return Ok(None);
            }
        }
    }
}

/// Encode one packet. Fails only if the text is too big to send.
fn encode(id: i32, kind: i32, body: &str) -> io::Result<Vec<u8>> {
    let text = body.as_bytes();
    if text.len() + 10 > MAX_PACKET {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The command is too long to send over RCON.",
        ));
    }
    // Fits in i32 because it is at most MAX_PACKET.
    let size = (text.len() + 10) as i32;
    let mut out = Vec::with_capacity(text.len() + 14);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(text);
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

/// Read a little-endian i32 at `at`. The caller checks that 4 bytes exist.
fn le_i32(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Run `fut`, failing with a TimedOut error labelled `what` if it takes longer than `limit`.
async fn with_deadline<T>(
    limit: Duration,
    what: &str,
    fut: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    match timeout(limit, fut).await {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{what} timed out"),
        )),
    }
}

fn closed_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "The RCON connection to the game was closed. The game may be restarting or shutting down; try again in a moment.",
    )
}

fn auth_failed() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "RCON authentication failed (wrong password): the game refused the password the panel has for it. If the password was changed in the game's own files, update it in the server's settings to match.",
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use tokio::net::TcpListener;
    use tokio::time::Instant;

    /// Packet type the game uses for command responses (not used by the client itself).
    const RESPONSE: i32 = 0;

    /// Read one packet from the fake game. Written independently of `encode`
    /// so the tests check the real wire format.
    async fn fake_read(sock: &mut TcpStream) -> (i32, i32, String) {
        let mut size = [0u8; 4];
        sock.read_exact(&mut size).await.unwrap();
        let length = i32::from_le_bytes(size) as usize;
        let mut rest = vec![0u8; length];
        sock.read_exact(&mut rest).await.unwrap();
        let id = i32::from_le_bytes(rest[0..4].try_into().unwrap());
        let kind = i32::from_le_bytes(rest[4..8].try_into().unwrap());
        let body = String::from_utf8(rest[8..length - 2].to_vec()).unwrap();
        (id, kind, body)
    }

    /// Write one packet from the fake game.
    async fn fake_write(sock: &mut TcpStream, id: i32, kind: i32, body: &str) {
        let mut out = Vec::new();
        out.extend_from_slice(&((body.len() + 10) as i32).to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(body.as_bytes());
        out.extend_from_slice(&[0, 0]);
        sock.write_all(&out).await.unwrap();
    }

    /// Start a fake game on 127.0.0.1 on a free port. `script` runs on the
    /// first connection.
    async fn fake_game<F, Fut>(script: F) -> u16
    where
        F: FnOnce(TcpStream) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            script(sock).await;
        });
        port
    }

    fn config(port: u16, password: &str, dialect: Dialect, timeout_ms: u64) -> RconConfig {
        RconConfig {
            host: "127.0.0.1".to_string(),
            port,
            password: password.to_string(),
            dialect,
            timeout: Duration::from_millis(timeout_ms),
        }
    }

    /// Login reply for a correct password: an empty response first (as some
    /// servers send), then the auth response with the same id.
    async fn accept_login(sock: &mut TcpStream, password: &str) -> i32 {
        let (id, kind, body) = fake_read(sock).await;
        assert_eq!(kind, AUTH);
        assert_eq!(body, password);
        fake_write(sock, id, RESPONSE, "").await;
        fake_write(sock, id, EXEC, "").await;
        id
    }

    #[tokio::test]
    async fn source_login_and_single_packet_command() {
        let port = fake_game(|mut sock| async move {
            accept_login(&mut sock, "secret").await;
            let (id, kind, body) = fake_read(&mut sock).await;
            assert_eq!((kind, body.as_str()), (EXEC, "status"));
            fake_write(&mut sock, id, RESPONSE, "all good").await;
        })
        .await;

        let mut rcon = Rcon::connect(&config(port, "secret", Dialect::Source, 2000))
            .await
            .unwrap();
        assert_eq!(rcon.send("status").await.unwrap(), "all good");
    }

    #[tokio::test]
    async fn wrong_password_is_permission_denied() {
        let port = fake_game(|mut sock| async move {
            let (_id, kind, _body) = fake_read(&mut sock).await;
            assert_eq!(kind, AUTH);
            // A wrong password is answered with id -1.
            fake_write(&mut sock, -1, EXEC, "").await;
        })
        .await;

        let err = Rcon::connect(&config(port, "nope", Dialect::Source, 2000))
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("wrong password"));
    }

    #[tokio::test]
    async fn sequential_dialect_takes_the_next_reply_even_with_wrong_ids() {
        // Like Conan: every reply's id is one less than the request's id.
        let port = fake_game(|mut sock| async move {
            let (id, _kind, body) = fake_read(&mut sock).await;
            assert_eq!(body, "pw");
            fake_write(&mut sock, id - 1, EXEC, "").await;
            for expected in ["ping", "save"] {
                let (id, _kind, body) = fake_read(&mut sock).await;
                assert_eq!(body, expected);
                fake_write(&mut sock, id - 1, RESPONSE, &format!("reply to {expected}")).await;
            }
        })
        .await;

        let mut rcon = Rcon::connect(&config(port, "pw", Dialect::Sequential, 2000))
            .await
            .unwrap();
        assert_eq!(rcon.send("ping").await.unwrap(), "reply to ping");
        assert_eq!(rcon.send("save").await.unwrap(), "reply to save");
    }

    #[tokio::test]
    async fn first_matching_packet_is_the_reply() {
        // A packet for some other id comes first and must be skipped. The first
        // packet with our id is the answer; later packets with that id are not joined.
        let port = fake_game(|mut sock| async move {
            accept_login(&mut sock, "pw").await;
            let (id, _kind, _body) = fake_read(&mut sock).await;
            fake_write(&mut sock, 999, RESPONSE, "not for us").await;
            fake_write(&mut sock, id, RESPONSE, "first").await;
            fake_write(&mut sock, id, RESPONSE, " second, not joined").await;
        })
        .await;

        let mut rcon = Rcon::connect(&config(port, "pw", Dialect::Source, 2000))
            .await
            .unwrap();
        assert_eq!(rcon.send("listplayers").await.unwrap(), "first");
    }

    #[tokio::test]
    async fn oversized_packet_is_rejected() {
        let port = fake_game(|mut sock| async move {
            accept_login(&mut sock, "pw").await;
            let _ = fake_read(&mut sock).await;
            // Only the size field: one byte over the limit. The client must
            // refuse it without waiting for a body that never comes.
            let too_big = (MAX_PACKET as i32) + 1;
            sock.write_all(&too_big.to_le_bytes()).await.unwrap();
            // Keep the socket open so the error is about the size, not EOF.
            tokio::time::sleep(Duration::from_secs(5)).await;
        })
        .await;

        let mut rcon = Rcon::connect(&config(port, "pw", Dialect::Source, 2000))
            .await
            .unwrap();
        let err = rcon.send("big").await.err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        let port = fake_game(|mut sock| async move {
            accept_login(&mut sock, "pw").await;
            // Read the command and never answer it.
            let _ = fake_read(&mut sock).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        })
        .await;

        let mut rcon = Rcon::connect(&config(port, "pw", Dialect::Source, 200))
            .await
            .unwrap();
        let started = Instant::now();
        let err = rcon.send("status").await.err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn send_no_reply_does_not_wait() {
        let port = fake_game(|mut sock| async move {
            accept_login(&mut sock, "pw").await;
            // The "say" is read but never answered.
            let (_id, kind, body) = fake_read(&mut sock).await;
            assert_eq!((kind, body.as_str()), (EXEC, "say hello"));
            // The next command is answered as normal.
            let (id, _kind, body) = fake_read(&mut sock).await;
            assert_eq!(body, "status");
            fake_write(&mut sock, id, RESPONSE, "ok").await;
        })
        .await;

        let mut rcon = Rcon::connect(&config(port, "pw", Dialect::Source, 1000))
            .await
            .unwrap();
        let started = Instant::now();
        rcon.send_no_reply("say hello").await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(rcon.send("status").await.unwrap(), "ok");
    }

    #[test]
    fn encode_writes_the_size_id_type_body_and_two_nuls() {
        let bytes = encode(7, EXEC, "ab").unwrap();
        assert_eq!(&bytes[0..4], &12i32.to_le_bytes());
        assert_eq!(&bytes[4..8], &7i32.to_le_bytes());
        assert_eq!(&bytes[8..12], &2i32.to_le_bytes());
        assert_eq!(&bytes[12..], b"ab\0\0");
    }
}

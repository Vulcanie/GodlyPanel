//! Valve Source "A2S" query over UDP. Used for Icarus, Conan Exiles, Valheim,
//! Enshrouded and 7 Days to Die.
//!
//! Each question works the way gamedig does it: send it, and if the server
//! answers with a challenge number (type 0x41), send the same question again
//! with that number attached. The player list is asked for the same way, but it
//! is optional: some servers never answer it (Conan Exiles), so a missing list
//! just means "no names".
//!
//! A split reply (one answer spread over several datagrams) is put back
//! together. Bzip2-compressed split replies are refused with an error instead of
//! being decoded, because nothing the panel polls needs them.

use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;

use crate::QueryState;

/// Every single (unsplit) packet starts with four 0xFF bytes, which read as the signed int -1.
const SINGLE_HEADER: [u8; 4] = [0xFF; 4];
/// A split packet starts with the signed int -2.
const SPLIT_HEADER: [u8; 4] = [0xFE, 0xFF, 0xFF, 0xFF];

const A2S_INFO: u8 = 0x54;
const A2S_PLAYER: u8 = 0x55;
const S2C_CHALLENGE: u8 = 0x41;
const S2A_INFO: u8 = 0x49;
const S2A_PLAYER: u8 = 0x44;

/// Text the A2S_INFO question must carry. Servers ignore the question without it.
const INFO_PAYLOAD: &[u8] = b"Source Engine Query\0";
/// Challenge round trips allowed for one question (gamedig also gives up after three).
const MAX_CHALLENGES: usize = 3;
/// Largest split reply we accept. Real replies use only a handful of fragments.
const MAX_FRAGMENTS: u8 = 32;
/// Datagrams read for one question before giving up on a server that keeps sending unrelated packets.
const MAX_DATAGRAMS: usize = 64;
/// Room for the biggest datagram a server might send.
const RECV_BUFFER: usize = 65_536;

/// Asks a Source server for its info and player list.
///
/// `port` is the query port (for Valheim and 7 Days to Die that is the game port + 1).
/// `timeout` applies to each question, so the player question can add another
/// `timeout` after the info question.
pub async fn query(host: &str, port: u16, timeout: Duration) -> io::Result<QueryState> {
    let target = resolve(host, port).await?;
    let socket = connect_udp(target).await?;

    let started = Instant::now();
    let info_body = ask(
        &socket,
        info_request(None),
        |key| info_request(Some(key)),
        S2A_INFO,
        timeout,
    )
    .await?;
    let ping_ms = elapsed_ms(started);
    let info = parse_info(&info_body)?;

    // A failed player question is not an error: the info still tells us the name and counts.
    let names = match ask(
        &socket,
        player_request(u32::MAX),
        player_request,
        S2A_PLAYER,
        timeout,
    )
    .await
    {
        Ok(body) => parse_players(&body).ok(),
        Err(_) => None,
    };
    let (player_count, players) = match names {
        // Count every entry, including blank names; only the named ones go in `players`.
        Some(all) => (
            count_u32(all.len()),
            all.into_iter().filter(|n| !n.is_empty()).collect(),
        ),
        None => (info.players, Vec::new()),
    };

    Ok(QueryState {
        name: info.name,
        max_players: info.max_players,
        players,
        player_count,
        ping_ms,
    })
}

/// The fields of an A2S_INFO reply that the panel uses.
struct Info {
    name: String,
    players: u32,
    max_players: u32,
}

/// Reads an A2S_INFO reply body (the bytes after the 0xFF header).
/// The rest of the reply (bots, visibility, version, extra data flags) is not needed and is not read.
fn parse_info(body: &[u8]) -> io::Result<Info> {
    let mut reader = Reader::new(body);
    if reader.read_u8()? != S2A_INFO {
        return Err(invalid("not an info reply"));
    }
    let _protocol = reader.read_u8()?;
    let name = reader.cstring()?;
    let _map = reader.cstring()?;
    let _folder = reader.cstring()?;
    let _game = reader.cstring()?;
    let _app_id = reader.read_u16()?;
    let players = reader.read_u8()?;
    let max_players = reader.read_u8()?;
    Ok(Info {
        name,
        players: u32::from(players),
        max_players: u32::from(max_players),
    })
}

/// Reads an A2S_PLAYER reply body and returns every entry's name, blank ones included,
/// so the caller can count them.
fn parse_players(body: &[u8]) -> io::Result<Vec<String>> {
    let mut reader = Reader::new(body);
    if reader.read_u8()? != S2A_PLAYER {
        return Err(invalid("not a player reply"));
    }
    let count = reader.read_u8()?;
    let mut names = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let _index = reader.read_u8()?;
        names.push(reader.cstring()?);
        let _score = reader.array::<4>()?; // signed 32-bit score
        let _seconds = reader.array::<4>()?; // 32-bit float: time connected
    }
    Ok(names)
}

/// The question for A2S_INFO. The challenge number, when we have one, goes at the end.
fn info_request(challenge: Option<u32>) -> Vec<u8> {
    let mut out = SINGLE_HEADER.to_vec();
    out.push(A2S_INFO);
    out.extend_from_slice(INFO_PAYLOAD);
    if let Some(key) = challenge {
        out.extend_from_slice(&key.to_le_bytes());
    }
    out
}

/// The question for A2S_PLAYER. The challenge number always goes after the type byte.
/// The first try sends 0xFFFFFFFF, which asks the server to hand out a real challenge.
fn player_request(challenge: u32) -> Vec<u8> {
    let mut out = SINGLE_HEADER.to_vec();
    out.push(A2S_PLAYER);
    out.extend_from_slice(&challenge.to_le_bytes());
    out
}

/// What one datagram turned out to be.
enum Datagram {
    /// A whole reply; the bytes start with the reply type.
    Single(Vec<u8>),
    /// One piece of a split reply.
    Fragment(Fragment),
    /// Not an A2S packet at all (stray traffic); skip it.
    Ignored,
}

struct Fragment {
    id: u32,
    total: u8,
    number: u8,
    payload: Vec<u8>,
}

/// Works out what a datagram is. Errors only when a packet claims to be A2S but is malformed.
fn split_datagram(buf: &[u8]) -> io::Result<Datagram> {
    let header = buf.get(..4);
    if header == Some(&SINGLE_HEADER[..]) {
        Ok(Datagram::Single(body_after(buf, 4)?))
    } else if header == Some(&SPLIT_HEADER[..]) {
        let mut reader = Reader::new(buf);
        reader.take(4)?;
        let id = reader.read_u32()?;
        let total = reader.read_u8()?;
        let number = reader.read_u8()?;
        // The size of this piece. The datagram length already tells us how big it is, so it is not used.
        let _size = reader.read_u16()?;
        // The top bit of the id means the reply is bzip2-compressed. We do not decode that.
        if id & 0x8000_0000 != 0 {
            return Err(invalid("compressed split replies are not supported"));
        }
        if total == 0 || total > MAX_FRAGMENTS || number >= total {
            return Err(invalid("split reply header is out of range"));
        }
        Ok(Datagram::Fragment(Fragment {
            id,
            total,
            number,
            payload: reader.rest().to_vec(),
        }))
    } else {
        Ok(Datagram::Ignored)
    }
}

/// Collects the pieces of one split reply. A new id means a new reply, so any
/// half-finished older one is dropped.
#[derive(Default)]
struct Assembly {
    id: Option<u32>,
    total: u8,
    parts: BTreeMap<u8, Vec<u8>>,
}

impl Assembly {
    /// Adds one piece. Returns the whole reply body once every piece has arrived.
    fn add(&mut self, fragment: Fragment) -> io::Result<Option<Vec<u8>>> {
        if self.id != Some(fragment.id) {
            *self = Self {
                id: Some(fragment.id),
                total: fragment.total,
                parts: BTreeMap::new(),
            };
        } else if self.total != fragment.total {
            return Err(invalid("split pieces disagree on how many there are"));
        }
        self.parts.insert(fragment.number, fragment.payload);
        if self.parts.len() < usize::from(self.total) {
            return Ok(None);
        }
        // The first piece carries the 0xFF header of the full reply, so the joined bytes start with it.
        let mut joined = Vec::new();
        for number in 0..self.total {
            let part = self
                .parts
                .get(&number)
                .ok_or_else(|| invalid("a split piece is missing"))?;
            joined.extend_from_slice(part);
        }
        Ok(Some(without_single_header(&joined)?))
    }
}

/// What the server sent back for one question.
enum Reply {
    Body(Vec<u8>),
    Challenge(u32),
}

/// Sends a question and waits for its reply. If the server asks for a challenge,
/// `resend` builds the question again with that number. Gives up after `timeout`.
async fn ask(
    socket: &UdpSocket,
    first: Vec<u8>,
    resend: impl Fn(u32) -> Vec<u8>,
    expect: u8,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    // The timeout is around the whole exchange, so a server that answers with garbage cannot keep us waiting.
    match tokio::time::timeout(timeout, ask_inner(socket, first, &resend, expect)).await {
        Ok(result) => result,
        Err(_elapsed) => Err(timed_out()),
    }
}

async fn ask_inner(
    socket: &UdpSocket,
    first: Vec<u8>,
    resend: &impl Fn(u32) -> Vec<u8>,
    expect: u8,
) -> io::Result<Vec<u8>> {
    let mut question = first;
    for _ in 0..=MAX_CHALLENGES {
        socket.send(&question).await?;
        match wait_for_reply(socket, expect).await? {
            Reply::Body(body) => return Ok(body),
            Reply::Challenge(key) => question = resend(key),
        }
    }
    Err(invalid("server kept asking for challenges"))
}

/// Reads datagrams until one is the reply we want, or a challenge request.
async fn wait_for_reply(socket: &UdpSocket, expect: u8) -> io::Result<Reply> {
    let mut buf = vec![0u8; RECV_BUFFER];
    let mut assembly = Assembly::default();
    for _ in 0..MAX_DATAGRAMS {
        let len = socket.recv(&mut buf).await?;
        let datagram = buf.get(..len).unwrap_or(&[]);
        let message = match split_datagram(datagram)? {
            Datagram::Ignored => continue,
            Datagram::Single(message) => message,
            Datagram::Fragment(fragment) => match assembly.add(fragment)? {
                Some(message) => message,
                None => continue,
            },
        };
        match message.first() {
            Some(&S2C_CHALLENGE) => {
                let mut reader = Reader::new(&message);
                reader.read_u8()?;
                return Ok(Reply::Challenge(reader.read_u32()?));
            }
            Some(&kind) if kind == expect => return Ok(Reply::Body(message)),
            // Anything else is a stray reply to an earlier question. Ignore it and keep waiting.
            _ => continue,
        }
    }
    Err(invalid("too many unrelated datagrams"))
}

/// Resolves the host name to one address. Used to pick the local socket's address family.
async fn resolve(host: &str, port: u16) -> io::Result<SocketAddr> {
    tokio::net::lookup_host((host, port))
        .await?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "host has no address"))
}

/// Opens a UDP socket that only talks to `target`, so stray packets from other hosts are dropped by the OS.
async fn connect_udp(target: SocketAddr) -> io::Result<UdpSocket> {
    let local = if target.is_ipv6() {
        SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
    } else {
        SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
    };
    let socket = UdpSocket::bind(local).await?;
    socket.connect(target).await?;
    Ok(socket)
}

fn body_after(buf: &[u8], skip: usize) -> io::Result<Vec<u8>> {
    buf.get(skip..).map(<[u8]>::to_vec).ok_or_else(short)
}

fn without_single_header(buf: &[u8]) -> io::Result<Vec<u8>> {
    if buf.get(..4) != Some(&SINGLE_HEADER[..]) {
        return Err(invalid("reassembled reply has no 0xFF header"));
    }
    body_after(buf, 4)
}

fn elapsed_ms(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
}

fn count_u32(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn short() -> io::Error {
    invalid("packet is shorter than its contents say")
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "no reply in time")
}

/// Reads little-endian fields from a byte slice. Every read checks the length first,
/// so a short or lying packet becomes an error instead of a panic.
struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or_else(short)?;
        let bytes = self.buf.get(self.pos..end).ok_or_else(short)?;
        self.pos = end;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let bytes = self.take(N)?;
        <[u8; N]>::try_from(bytes).map_err(|_| short())
    }

    fn read_u8(&mut self) -> io::Result<u8> {
        Ok(u8::from_le_bytes(self.array()?))
    }

    fn read_u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// A zero-terminated string. Bad UTF-8 is replaced rather than rejected: server names often contain odd bytes.
    fn cstring(&mut self) -> io::Result<String> {
        let rest = self.buf.get(self.pos..).ok_or_else(short)?;
        let len = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| invalid("string has no terminator"))?;
        let text = self.take(len)?;
        self.take(1)?; // the terminator itself
        Ok(String::from_utf8_lossy(text).into_owned())
    }

    fn rest(&self) -> &'a [u8] {
        self.buf.get(self.pos..).unwrap_or(&[])
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// A complete A2S_INFO reply with the given name and counts.
    fn info_packet(name: &str, players: u8, max: u8) -> Vec<u8> {
        let mut out = SINGLE_HEADER.to_vec();
        out.push(S2A_INFO);
        out.push(17); // protocol
        for text in [name, "map", "folder", "game"] {
            out.extend_from_slice(text.as_bytes());
            out.push(0);
        }
        out.extend_from_slice(&[0x00, 0x00]); // app id
        out.push(players);
        out.push(max);
        out.push(0); // bots
        out.extend_from_slice(&[b'd', b'l', 0, 0]); // server type, environment, visibility, vac
        out.extend_from_slice(b"1.0.0\0");
        out
    }

    /// A complete A2S_PLAYER reply listing the given names (use "" for a blank entry).
    fn players_packet(names: &[&str]) -> Vec<u8> {
        let mut out = SINGLE_HEADER.to_vec();
        out.push(S2A_PLAYER);
        out.push(u8::try_from(names.len()).unwrap());
        for (index, name) in names.iter().enumerate() {
            out.push(u8::try_from(index).unwrap());
            out.extend_from_slice(name.as_bytes());
            out.push(0);
            out.extend_from_slice(&[0; 4]); // score
            out.extend_from_slice(&[0; 4]); // time connected
        }
        out
    }

    fn challenge_packet(key: u32) -> Vec<u8> {
        let mut out = SINGLE_HEADER.to_vec();
        out.push(S2C_CHALLENGE);
        out.extend_from_slice(&key.to_le_bytes());
        out
    }

    /// One piece of a split reply, with the size field set to zero (the reader ignores it).
    fn fragment_packet(id: u32, total: u8, number: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = SPLIT_HEADER.to_vec();
        out.extend_from_slice(&id.to_le_bytes());
        out.push(total);
        out.push(number);
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn parses_info_name_and_counts() {
        let info = parse_info(&info_packet("Test Server", 3, 16)[4..]).unwrap();
        assert_eq!(info.name, "Test Server");
        assert_eq!(info.players, 3);
        assert_eq!(info.max_players, 16);
    }

    #[test]
    fn info_cut_short_is_an_error() {
        let packet = info_packet("Test Server", 3, 16);
        assert!(parse_info(&packet[4..10]).is_err());
    }

    #[test]
    fn players_keep_blank_entries_in_the_list() {
        let names = parse_players(&players_packet(&["alice", "", "bob"])[4..]).unwrap();
        assert_eq!(names, vec!["alice", "", "bob"]);
    }

    #[test]
    fn player_list_shorter_than_its_count_is_an_error() {
        let mut packet = players_packet(&["alice", "bob"]);
        packet.truncate(packet.len() - 9);
        assert!(parse_players(&packet[4..]).is_err());
    }

    #[test]
    fn stray_bytes_are_ignored_not_fatal() {
        assert!(matches!(
            split_datagram(b"junk").unwrap(),
            Datagram::Ignored
        ));
    }

    #[test]
    fn compressed_split_reply_is_refused() {
        let packet = fragment_packet(0x8000_0001, 1, 0, b"x");
        assert!(split_datagram(&packet).is_err());
    }

    #[test]
    fn split_reply_is_put_back_together() {
        let full = info_packet("Split Server", 1, 4);
        let (first, second) = full.split_at(full.len() / 2);
        let mut assembly = Assembly::default();
        let Datagram::Fragment(a) = split_datagram(&fragment_packet(7, 2, 0, first)).unwrap()
        else {
            panic!("expected a fragment");
        };
        assert!(assembly.add(a).unwrap().is_none());
        let Datagram::Fragment(b) = split_datagram(&fragment_packet(7, 2, 1, second)).unwrap()
        else {
            panic!("expected a fragment");
        };
        let body = assembly.add(b).unwrap().expect("all pieces arrived");
        assert_eq!(parse_info(&body).unwrap().name, "Split Server");
    }

    #[test]
    fn split_header_out_of_range_is_an_error() {
        // number 2 of a 2-piece reply does not exist
        assert!(split_datagram(&fragment_packet(1, 2, 2, b"x")).is_err());
        // zero pieces is not a reply
        assert!(split_datagram(&fragment_packet(1, 0, 0, b"x")).is_err());
    }

    /// A UDP server that answers the A2S questions, including the challenge round trip.
    /// Its player list has blank names so the test can check they are counted but not listed.
    async fn fake_source_server() -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            loop {
                let Ok((len, peer)) = socket.recv_from(&mut buf).await else {
                    return;
                };
                let packet = buf.get(..len).unwrap_or(&[]);
                let reply = match packet.get(4) {
                    // info question with the challenge attached: answer with the info
                    Some(&A2S_INFO)
                        if packet.get(25..29) == Some(&0x1234_5678u32.to_le_bytes()[..]) =>
                    {
                        info_packet("Fake Valheim", 3, 10)
                    }
                    // first info question has no challenge: hand one out
                    Some(&A2S_INFO) if packet.len() == 25 => challenge_packet(0x1234_5678),
                    // first player question carries 0xFFFFFFFF: hand out a challenge
                    Some(&A2S_PLAYER) if packet.get(5..9) == Some(&[0xFF; 4][..]) => {
                        challenge_packet(0x0BAD_F00D)
                    }
                    Some(&A2S_PLAYER)
                        if packet.get(5..9) == Some(&0x0BAD_F00Du32.to_le_bytes()[..]) =>
                    {
                        players_packet(&["alice", "", ""])
                    }
                    _ => continue,
                };
                let _ = socket.send_to(&reply, peer).await;
            }
        });
        addr
    }

    /// A UDP server that sends the same datagram in answer to everything.
    async fn reply_server(reply: Vec<u8>) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((_, peer)) = socket.recv_from(&mut buf).await {
                let _ = socket.send_to(&reply, peer).await;
            }
        });
        addr
    }

    #[tokio::test]
    async fn query_follows_challenges_and_skips_blank_names() {
        let addr = fake_source_server().await;
        let state = query("127.0.0.1", addr.port(), Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(state.name, "Fake Valheim");
        assert_eq!(state.max_players, 10);
        assert_eq!(state.player_count, 3);
        assert_eq!(state.players, vec!["alice".to_string()]);
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        let err = query("127.0.0.1", port, Duration::from_millis(200))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn half_a_split_reply_times_out_instead_of_hanging() {
        let full = info_packet("Half", 0, 4);
        let (first, _) = full.split_at(full.len() / 2);
        let addr = reply_server(fragment_packet(9, 2, 0, first)).await;
        let err = query("127.0.0.1", addr.port(), Duration::from_millis(200))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn malformed_info_reply_is_an_error_not_a_panic() {
        // The 0xFF header and the info type, then nothing else.
        let addr = reply_server(vec![0xFF, 0xFF, 0xFF, 0xFF, S2A_INFO]).await;
        let err = query("127.0.0.1", addr.port(), Duration::from_secs(2))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn garbage_reply_is_an_error_not_a_panic() {
        let addr = reply_server(b"\x00\x01garbage with no header".to_vec()).await;
        let result = query("127.0.0.1", addr.port(), Duration::from_millis(200)).await;
        assert!(result.is_err());
    }
}

//! Addresses in the stored server entries (Node's `serverAddresses.js` `withoutAddress` and `tidyStoredAddresses`, and the launch-flag
//! port of `util/scriptPorts.js`). The text matches are written out by hand: they are the patterns Node uses, with the same reach.

use serde_json::{json, Map, Value};

use super::super::PanelHost;
use crate::audit::data;
use crate::identity::now_ms;
use crate::routes::js_string;

fn is_label(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

/// The end of a `host:port` address that starts at `at`: an IPv4 address or a dotted name, a colon, then one to five digits.
fn address_end(text: &[u8], at: usize) -> Option<usize> {
    let mut end = at;
    while end < text.len() && (is_label(text[end]) || text[end] == b'.') {
        end += 1;
    }
    let run = &text[at..end];
    let labelled = run.first().is_some_and(|b| is_label(*b))
        && run.contains(&b'.')
        && run.split(|b| *b == b'.').all(|label| !label.is_empty());
    if !labelled || text.get(end) != Some(&b':') {
        return None;
    }
    let digits = text[end + 1..]
        .iter()
        .take(5)
        .take_while(|b| b.is_ascii_digit())
        .count();
    (digits > 0).then_some(end + 1 + digits)
}

/// The end of an address with the brackets and spaces that may surround it, starting at `at`: `( 1.2.3.4:5 )`.
fn embedded_end(text: &[u8], at: usize) -> Option<usize> {
    let skip_space = |mut i: usize| {
        while i < text.len() && text[i].is_ascii_whitespace() {
            i += 1;
        }
        i
    };
    let mut j = skip_space(at);
    if text.get(j) == Some(&b'(') {
        j += 1;
    }
    j = skip_space(j);
    let mut end = address_end(text, j)?;
    end = skip_space(end);
    if text.get(end) == Some(&b')') {
        end += 1;
    }
    Some(end)
}

/// The text with every address taken out of it.
fn strip(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match embedded_end(bytes, i) {
            Some(end) => i = end,
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether the whole text is one address.
pub fn is_whole_address(text: &str) -> bool {
    let trimmed = text.trim();
    address_end(trimmed.as_bytes(), 0) == Some(trimmed.len())
}

/// A session name without an address typed into it: `GodlyHeroes( 203.0.113.10:7777 )` is `GodlyHeroes`, and a name that is only an
/// address is empty. `None` when there was no address to take out.
pub fn without_address(session: &str) -> Option<String> {
    if is_whole_address(session) {
        return Some(String::new());
    }
    let cleaned = strip(session).trim().to_string();
    (cleaned != session.trim()).then_some(cleaned)
}

/// The value of one launch flag at `at`: the name (any case), then `=` or spaces, then digits.
fn flag_value(bytes: &[u8], at: usize, name: &str) -> Option<u16> {
    let end = at + name.len();
    if !bytes.get(at..end)?.eq_ignore_ascii_case(name.as_bytes()) {
        return None;
    }
    let mut j = end;
    if bytes.get(j) == Some(&b'=') {
        j += 1;
    } else {
        let start = j;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j == start {
            return None;
        }
    }
    let digits = bytes[j..].iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    std::str::from_utf8(&bytes[j..j + digits])
        .ok()?
        .parse::<u16>()
        .ok()
}

/// The game port a start script sets with a launch flag (`-port=7777`, `-publicport 7777`, `?ServerPort=7777`, ...), for the games
/// whose entry does not record it. The first one found, as Node's `detectFromScript` takes it.
pub fn port_in_script(text: &str) -> Option<u16> {
    let bytes = text.as_bytes();
    for at in 0..bytes.len() {
        let after = match bytes[at] {
            b'-' if at == 0 || bytes[at - 1].is_ascii_whitespace() => at + 1,
            b'?' => at + 1,
            _ => continue,
        };
        for name in ["port", "publicport", "serverport"] {
            if let Some(port) = flag_value(bytes, after, name) {
                return Some(port);
            }
        }
    }
    None
}

/// Node's `tidyStoredAddresses`: once the public address is set, the addresses typed into the stored session names and join
/// addresses are taken out, since both follow the public address and the game port now. Records what changed; returns the servers.
pub async fn tidy(host: &PanelHost) -> Vec<String> {
    let public = host
        .ops
        .config
        .document()
        .pointer("/network/publicAddress")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if public.is_empty() {
        return Vec::new();
    }
    let mut changed = Vec::new();
    for server in host.content.servers.all().await {
        let name = js_string(server.get("name"));
        if name.is_empty() {
            continue;
        }
        let mut patch = Map::new();
        if let Some(session) = server
            .get("sessionName")
            .and_then(Value::as_str)
            .and_then(without_address)
        {
            patch.insert("sessionName".into(), json!(session));
        }
        if server
            .get("joinAddress")
            .and_then(Value::as_str)
            .is_some_and(is_whole_address)
        {
            patch.insert("joinAddress".into(), json!(""));
        }
        if patch.is_empty() {
            continue;
        }
        if host
            .content
            .servers
            .update(&name, Value::Object(patch))
            .await
            .is_ok()
        {
            changed.push(name);
        }
    }
    if !changed.is_empty() {
        let message = format!(
            "Addresses now follow the public address ({public}) and each server's game port: updated {}.",
            changed.join(", ")
        );
        let mut details = data(&[]);
        details.insert("servers".into(), json!(changed));
        host.state.audit.record(
            now_ms(),
            "server.addresses_updated",
            "info",
            &message,
            Some(details),
        );
    }
    changed
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_whole_address_is_one_host_and_port() {
        assert!(is_whole_address("203.0.113.10:25569"));
        assert!(is_whole_address(" play.example.com:7777 "));
        assert!(!is_whole_address("Heroes 203.0.113.10:7777"));
        assert!(!is_whole_address("203.0.113.10"));
        assert!(
            !is_whole_address("203.0.113.10:123456"),
            "at most five digits"
        );
    }

    #[test]
    fn an_address_in_a_session_name_is_taken_out_with_its_brackets() {
        assert_eq!(
            without_address("GodlyHeroes( 203.0.113.10:7777 )").as_deref(),
            Some("GodlyHeroes")
        );
        assert_eq!(without_address("203.0.113.10:7777").as_deref(), Some(""));
        assert_eq!(without_address("Plain name"), None, "nothing to take out");
        assert_eq!(
            without_address("Hi play.example.com:7777 there").as_deref(),
            Some("Hithere")
        );
    }

    #[test]
    fn a_launch_flag_gives_the_game_port() {
        assert_eq!(
            port_in_script("ArkAscendedServer.exe Map?listen -port=7777 -log"),
            Some(7777)
        );
        assert_eq!(port_in_script("run -PublicPort 7778"), Some(7778));
        assert_eq!(port_in_script("Map?ServerPort=7779?Other"), Some(7779));
        assert_eq!(
            port_in_script("-queryport=27015"),
            None,
            "that is the query port"
        );
        assert_eq!(
            port_in_script("-myport=5"),
            None,
            "the flag must start its own word"
        );
    }
}

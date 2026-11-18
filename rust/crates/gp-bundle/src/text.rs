//! Path rules, token rules and byte rewriting. The path and key rules are the ones the Node panel uses in
//! serverBundle.js and bundleImport.js; the rewriting works on bytes so that a text file that is not UTF-8 is not damaged.

use serde_json::{Map, Value};

pub(crate) const ROOT_TOKEN: &str = "{{serverRoot}}";
pub(crate) const NAME_TOKEN: &str = "{{serverName}}";

/// A Windows-style path made lexically clean: both separators accepted, `.` and empty parts dropped, `..` taking
/// back one part. Case is kept.
pub(crate) fn lex(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("\\")
}

/// The lexically clean path in lower case, for comparing paths.
fn key(path: &str) -> String {
    lex(path).to_ascii_lowercase()
}

/// Whether `child` is `parent` or sits under it. Compared without regard to case, as Windows does.
pub(crate) fn inside(child: &str, parent: &str) -> bool {
    let child = key(child);
    let parent = key(parent);
    if parent.is_empty() {
        return false;
    }
    child == parent
        || child
            .strip_prefix(parent.as_str())
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// The part of `abs` below `root`, with forward slashes, "" for `root` itself, or `None` when `abs` is outside it.
pub(crate) fn rel_of(root: &str, abs: &str) -> Option<String> {
    let root_clean = lex(root);
    let abs_clean = lex(abs);
    let root_key = root_clean.to_ascii_lowercase();
    let abs_key = abs_clean.to_ascii_lowercase();
    if abs_key == root_key {
        return Some(String::new());
    }
    let rest = abs_key
        .strip_prefix(root_key.as_str())?
        .strip_prefix('\\')?;
    // The key is the same length as the text (ASCII lower case), so the original case is at the same place.
    let original = abs_clean.get(abs_clean.len() - rest.len()..)?;
    Some(original.replace('\\', "/"))
}

/// Joins a folder and a path below it, both with forward slashes, dropping empty parts.
pub(crate) fn join_rel(base: &str, rel: &str) -> String {
    let rel = rel.replace('\\', "/");
    [base, rel.trim_matches('/')]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// A string that is a path on some drive, or a network path. A drive letter must stand alone (not the tail of a word,
/// as in `https://`) and be followed by one slash.
pub(crate) fn is_machine_path(text: &str) -> bool {
    if text.starts_with("\\\\") {
        return true;
    }
    let b = text.as_bytes();
    (0..b.len()).any(|i| {
        b[i].is_ascii_alphabetic()
            && b.get(i + 1) == Some(&b':')
            && matches!(b.get(i + 2), Some(b'\\' | b'/'))
            && !matches!(b.get(i + 3), Some(b'\\' | b'/'))
            && (i == 0 || !b[i - 1].is_ascii_alphabetic())
    })
}

/// The drive paths that appear in a text, each from its drive letter up to a space or a quote, comma, semicolon,
/// pipe or angle bracket.
pub(crate) fn drive_paths(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let starts = b[i].is_ascii_alphabetic()
            && b.get(i + 1) == Some(&b':')
            && matches!(b.get(i + 2), Some(b'\\' | b'/'))
            && (i == 0 || !b[i - 1].is_ascii_alphabetic());
        if !starts {
            i += 1;
            continue;
        }
        let end = b[i..]
            .iter()
            .position(|c| {
                matches!(
                    c,
                    b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b';' | b',' | b'|' | b'<' | b'>'
                )
            })
            .map_or(b.len(), |p| i + p);
        out.push(&text[i..end]);
        i = end;
    }
    out
}

/// A value that, once the folder is rebased, still leaves the folder: a token that was not filled, a network path, a
/// `..` step, or a drive path outside `dest`.
pub(crate) fn leaves_folder(text: &str, dest: &str) -> bool {
    if text.contains("{{") {
        return true;
    }
    if text.starts_with("\\\\")
        || text.starts_with("//")
        || text.split(['\\', '/']).any(|part| part == "..")
    {
        return true;
    }
    drive_paths(text).iter().any(|path| !inside(path, dest))
}

/// A name in an archive that would land outside its folder: absolute, a drive letter, or with a `..` part.
pub(crate) fn unsafe_entry(name: &str) -> bool {
    let normal = name.replace('\\', "/");
    let b = normal.as_bytes();
    normal.starts_with('/')
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || normal.split('/').any(|part| part == "..")
}

/// A name Windows cannot hold, or that it would read as something other than a plain name: a character Windows
/// forbids, a control character, a part ending in a dot or a space, or a reserved device name.
pub(crate) fn unsafe_name(name: &str) -> bool {
    let normal = name.replace('\\', "/");
    let normal = normal.trim_end_matches('/');
    if normal
        .chars()
        .any(|c| matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*') || c < ' ')
    {
        return true;
    }
    normal.split('/').any(|part| {
        part.ends_with('.')
            || part.ends_with(' ')
            || is_reserved(part.split('.').next().unwrap_or(""))
    })
}

fn is_reserved(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        other => {
            let b = other.as_bytes();
            b.len() == 4
                && (other.starts_with("COM") || other.starts_with("LPT"))
                && (b'1'..=b'9').contains(&b[3])
        }
    }
}

/// Whether a key holds a password, token or key. The name decides: `pass`, `secret` or `token` anywhere, or `api`,
/// then at most one character, then `key`.
pub(crate) fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower.contains("pass") || lower.contains("secret") || lower.contains("token") {
        return true;
    }
    let b = lower.as_bytes();
    (0..b.len()).any(|i| {
        b[i..].starts_with(b"api") && {
            let after = &b[i + 3..];
            after.starts_with(b"key") || after.get(1..).is_some_and(|r| r.starts_with(b"key"))
        }
    })
}

/// A string literal to replace in a text: the text it is replaced with, and whether it must stand alone (not sit
/// next to a letter or digit) and match the case exactly. Non-exact pairs match ASCII letters in any case.
#[derive(Debug, Clone)]
pub(crate) struct Pair {
    from: Vec<u8>,
    to: Vec<u8>,
    exact: bool,
}

impl Pair {
    pub(crate) fn plain(from: &str, to: &str) -> Self {
        Self {
            from: from.as_bytes().to_vec(),
            to: to.as_bytes().to_vec(),
            exact: false,
        }
    }

    pub(crate) fn exact(from: &str, to: &str) -> Self {
        Self {
            from: from.as_bytes().to_vec(),
            to: to.as_bytes().to_vec(),
            exact: true,
        }
    }
}

/// The text with every pair replaced in turn, as the Node panel's `rewriteStrings` does.
pub(crate) fn rewrite(input: &[u8], pairs: &[Pair]) -> Vec<u8> {
    let mut current = input.to_vec();
    for pair in pairs {
        if !pair.from.is_empty() {
            current = replace_one(&current, pair);
        }
    }
    current
}

fn replace_one(input: &[u8], pair: &Pair) -> Vec<u8> {
    let n = pair.from.len();
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let window = input.get(i..i + n);
        let same = window.is_some_and(|w| {
            if pair.exact {
                w == pair.from.as_slice()
            } else {
                w.eq_ignore_ascii_case(&pair.from)
            }
        });
        let alone = !pair.exact
            || ((i == 0 || !input[i - 1].is_ascii_alphanumeric())
                && !matches!(input.get(i + n), Some(c) if c.is_ascii_alphanumeric()));
        if same && alone {
            out.extend_from_slice(&pair.to);
            i += n;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    out
}

/// A string with the pairs applied. Text that is not valid UTF-8 after the change is kept with replacement characters.
pub(crate) fn rewrite_str(text: &str, pairs: &[Pair]) -> String {
    bytes_to_string(rewrite(text.as_bytes(), pairs))
}

pub(crate) fn bytes_to_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Every string in a value rewritten with the pairs. Keys are kept as they are.
pub(crate) fn rewrite_value(value: &Value, pairs: &[Pair]) -> Value {
    match value {
        Value::String(text) => Value::String(rewrite_str(text, pairs)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| rewrite_value(v, pairs)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), rewrite_value(v, pairs)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Replaces the tokens in a text. `resolve` gives the text for a token's name (the part between the braces), or `None`
/// to leave that token as it is. A token is `{{` then a name with no braces in it then `}}`.
pub(crate) fn fill_tokens(
    input: &[u8],
    mut resolve: impl FnMut(&str) -> Option<String>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i..].starts_with(b"{{") {
            let start = i + 2;
            let end = input[start..]
                .iter()
                .position(|&c| c == b'{' || c == b'}')
                .map_or(input.len(), |p| start + p);
            if end > start && input[end..].starts_with(b"}}") {
                if let Some(value) = std::str::from_utf8(&input[start..end])
                    .ok()
                    .and_then(&mut resolve)
                {
                    out.extend_from_slice(value.as_bytes());
                    i = end + 2;
                    continue;
                }
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// Whether a value is a string that holds a path of some other place.
pub(crate) fn is_machine_string(value: &Value) -> bool {
    value.as_str().is_some_and(is_machine_path)
}

/// Takes out every key (and array item) that still holds a path of another place, and records its name in `dropped`.
/// `where_` is the name of the value's own place, as the manifest reports it.
pub(crate) fn drop_machine_paths(value: Value, where_: &str, dropped: &mut Vec<String>) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let here = format!("{where_}[{i}]");
                    if is_machine_string(&v) {
                        dropped.push(here);
                        None
                    } else {
                        Some(drop_machine_paths(v, &here, dropped))
                    }
                })
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let here = if where_.is_empty() {
                    k.clone()
                } else {
                    format!("{where_}.{k}")
                };
                if is_machine_string(&v) {
                    dropped.push(here);
                } else {
                    let kept = drop_machine_paths(v, &here, dropped);
                    out.insert(k, kept);
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_paths_are_recognised() {
        assert!(is_machine_path("C:\\Games\\x"));
        assert!(is_machine_path("see D:/saves"));
        assert!(is_machine_path("\\\\server\\share"));
        assert!(!is_machine_path("https://example.com/a"));
        assert!(!is_machine_path("C:\\\\double"));
        assert!(!is_machine_path("relative\\path"));
    }

    #[test]
    fn secret_keys_match_the_node_pattern() {
        assert!(is_secret_key("rconPassword"));
        assert!(is_secret_key("adminSecret"));
        assert!(is_secret_key("apiKey"));
        assert!(is_secret_key("api_key"));
        assert!(is_secret_key("accessToken"));
        assert!(!is_secret_key("port"));
        assert!(!is_secret_key("apiary"));
    }

    #[test]
    fn exact_pairs_need_a_boundary() {
        let pairs = [Pair::exact("abc", "X")];
        assert_eq!(rewrite_str("abc abcd xabc abc", &pairs), "X abcd xabc X");
    }

    #[test]
    fn plain_pairs_ignore_case() {
        let pairs = [Pair::plain("C:\\Srv", "{{serverRoot}}")];
        assert_eq!(rewrite_str("c:\\srv\\a", &pairs), "{{serverRoot}}\\a");
    }

    #[test]
    fn tokens_fill_only_when_valid() {
        let out = fill_tokens(
            b"{{serverRoot}} {{x}} {{{serverName}}} {{secret:p}}",
            |t| match t {
                "serverRoot" => Some("R".into()),
                "serverName" => Some("N".into()),
                other => other.strip_prefix("secret:").map(|f| format!("<{f}>")),
            },
        );
        assert_eq!(
            String::from_utf8(out).ok().as_deref(),
            Some("R {{x}} {N} <p>")
        );
    }

    #[test]
    fn folder_checks() {
        assert!(inside("C:\\Srv\\a", "c:\\srv"));
        assert!(!inside("C:\\Srv2\\a", "C:\\Srv"));
        assert_eq!(
            rel_of("C:\\Srv", "C:\\srv\\Saved\\x.ini").as_deref(),
            Some("Saved/x.ini")
        );
        assert_eq!(rel_of("C:\\Srv", "D:\\other"), None);
        assert!(leaves_folder("C:\\Other\\x", "C:\\Srv"));
        assert!(!leaves_folder("C:\\Srv\\x", "C:\\Srv"));
        assert!(leaves_folder("..\\x", "C:\\Srv"));
    }

    #[test]
    fn windows_names() {
        assert!(unsafe_name("CON.txt"));
        assert!(unsafe_name("a:b"));
        assert!(unsafe_name("trailing."));
        assert!(!unsafe_name("Saved/Config/x.ini"));
        assert!(unsafe_entry("../x"));
        assert!(unsafe_entry("C:/x"));
        assert!(!unsafe_entry("a/b"));
    }
}

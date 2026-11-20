//! Importing an older install (Node's `services/importService.js`): the legacy `servers.js` file is read with a small literal
//! parser (no JavaScript is run), each entry is checked the way Node checks it, and a folder scan suggests servers to add.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{json, Map, Value};

const NOT_EXPORTED: &str = "That file doesn't export a SERVERS_TO_QUERY array.";
const KNOWN_METHODS: [&str; 3] = ["rcon", "gamedig", "process"];
/// Names that `in Object.prototype` would catch in Node.
const PROTOTYPE_NAMES: [&str; 12] = [
    "constructor",
    "toString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "__proto__",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

/// Removes `//` and `/* */` comments outside quoted text, keeping the rest exactly.
fn strip_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' || c == '`' {
            quote = Some(c);
            out.push(c);
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
            out.push(' ');
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// A literal parser for the JSON-like values a `servers.js` holds: arrays, objects, quoted strings, numbers, `true`, `false`
/// and `null`. Anything else (identifiers, calls, template strings, operators) is refused.
struct Literal<'a> {
    chars: &'a [char],
    at: usize,
}

impl Literal<'_> {
    fn skip_space(&mut self) {
        while self.chars.get(self.at).is_some_and(|c| c.is_whitespace()) {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn value(&mut self) -> Option<Value> {
        self.skip_space();
        match self.peek()? {
            '[' => self.array(),
            '{' => self.object(),
            '"' | '\'' => self.string().map(Value::String),
            '-' | '+' | '0'..='9' => self.number(),
            c if c.is_ascii_alphabetic() || c == '_' || c == '$' => match self.word().as_str() {
                "true" => Some(Value::Bool(true)),
                "false" => Some(Value::Bool(false)),
                "null" => Some(Value::Null),
                _ => None,
            },
            _ => None,
        }
    }

    fn array(&mut self) -> Option<Value> {
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.skip_space();
            match self.peek()? {
                ']' => {
                    self.at += 1;
                    return Some(Value::Array(items));
                }
                _ => {
                    items.push(self.value()?);
                    self.skip_space();
                    match self.peek()? {
                        ',' => self.at += 1,
                        ']' => {}
                        _ => return None,
                    }
                }
            }
        }
    }

    fn object(&mut self) -> Option<Value> {
        self.at += 1;
        let mut map = Map::new();
        loop {
            self.skip_space();
            match self.peek()? {
                '}' => {
                    self.at += 1;
                    return Some(Value::Object(map));
                }
                '"' | '\'' => {
                    let key = self.string()?;
                    self.entry(&mut map, key)?;
                }
                c if c.is_ascii_alphabetic() || c == '_' || c == '$' => {
                    let key = self.word();
                    self.entry(&mut map, key)?;
                }
                _ => return None,
            }
        }
    }

    /// `: value`, then `,` or `}` (a trailing comma is allowed).
    fn entry(&mut self, map: &mut Map<String, Value>, key: String) -> Option<()> {
        self.skip_space();
        if self.peek()? != ':' {
            return None;
        }
        self.at += 1;
        let value = self.value()?;
        map.insert(key, value);
        self.skip_space();
        match self.peek()? {
            ',' => self.at += 1,
            '}' => {}
            _ => return None,
        }
        Some(())
    }

    fn word(&mut self) -> String {
        let start = self.at;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        {
            self.at += 1;
        }
        self.chars[start..self.at].iter().collect()
    }

    fn string(&mut self) -> Option<String> {
        let quote = self.peek()?;
        self.at += 1;
        let mut out = String::new();
        loop {
            let c = self.peek()?;
            self.at += 1;
            if c == quote {
                return Some(out);
            }
            if c != '\\' {
                if c == '\n' {
                    return None;
                }
                out.push(c);
                continue;
            }
            let e = self.peek()?;
            self.at += 1;
            match e {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'v' => out.push('\u{b}'),
                '0' => out.push('\0'),
                'u' => out.push(self.hex(4)?),
                'x' => out.push(self.hex(2)?),
                '\n' => {}
                other => out.push(other),
            }
        }
    }

    fn hex(&mut self, digits: usize) -> Option<char> {
        let text: String = self.chars.get(self.at..self.at + digits)?.iter().collect();
        self.at += digits;
        char::from_u32(u32::from_str_radix(&text, 16).ok()?)
    }

    fn number(&mut self) -> Option<Value> {
        let start = self.at;
        if matches!(self.peek(), Some('-' | '+')) {
            self.at += 1;
        }
        while self.peek().is_some_and(|c| {
            c.is_ascii_digit() || c == '.' || c == 'e' || c == 'E' || c == '+' || c == '-'
        }) {
            self.at += 1;
        }
        let text: String = self.chars[start..self.at].iter().collect();
        let n: f64 = text.trim_start_matches('+').parse().ok()?;
        if n.fract() == 0.0 && n.abs() < 9.0e15 {
            Some(json!(n as i64))
        } else {
            Some(Value::from(n))
        }
    }
}

/// The `SERVERS_TO_QUERY` array a legacy file exports. Anything else is the Node message.
pub fn parse_servers_to_query(text: &str) -> Result<Vec<Value>, String> {
    let clean = strip_comments(text);
    let chars: Vec<char> = clean.chars().collect();
    let needle: Vec<char> = "SERVERS_TO_QUERY".chars().collect();
    let found = (0..chars.len()).find(|&i| {
        chars[i..].starts_with(&needle)
            && (i == 0 || !is_word(chars[i - 1]))
            && chars.get(i + needle.len()).is_some_and(|c| !is_word(*c))
    });
    let Some(index) = found else {
        return Err(NOT_EXPORTED.into());
    };
    let before: String = chars[..index].iter().collect();
    let mut words = before.split_whitespace().rev();
    let keyword = words.next();
    let export = words.next();
    let exported = matches!(keyword, Some("const" | "let" | "var")) && export == Some("export");
    if !exported {
        return Err(NOT_EXPORTED.into());
    }
    let mut at = index + needle.len();
    while chars.get(at).is_some_and(|c| c.is_whitespace()) {
        at += 1;
    }
    if chars.get(at) != Some(&'=') {
        return Err(NOT_EXPORTED.into());
    }
    let mut literal = Literal {
        chars: &chars,
        at: at + 1,
    };
    match literal.value() {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(NOT_EXPORTED.into()),
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

/// Reads a legacy file from disk (Node's `readLegacyServersFile`).
pub fn read_servers_file(path: &Path) -> Result<Vec<Value>, String> {
    if !path.exists() {
        return Err(format!("No file at {}", path.display()));
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    parse_servers_to_query(&text)
}

/// The name rule: 1 to 64 characters, none of `<>:"/\|?*` or a control character (Node's `NAME_PATTERN`).
fn name_ok(name: &str) -> bool {
    let len = name.chars().count();
    (1..=64).contains(&len)
        && !name.chars().any(|c| {
            matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20
        })
}

/// Node's `js_string`-like text for a value in a message: `JSON.stringify` for strings and numbers.
fn shown(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(v) => v.to_string(),
    }
}

/// Node's `validateEntry`: errors refuse the entry, warnings keep it and are shown for attention.
fn validate(
    entry: &Value,
    seen_names: &HashSet<String>,
    seen_ports: &mut HashMap<u64, String>,
) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let Some(object) = entry.as_object() else {
        return (vec!["Not an object.".into()], warnings);
    };
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match name {
        Some(text) if name_ok(text) && !PROTOTYPE_NAMES.contains(&text.trim()) => {
            if seen_names.contains(text) {
                errors.push(format!("Duplicate name \"{text}\"."));
            }
        }
        _ => errors.push(format!(
            "Invalid or missing name: {}",
            shown(object.get("name"))
        )),
    }
    if let Some(method) = object
        .get("method")
        .filter(|m| m.is_string() && !m.as_str().unwrap_or_default().is_empty())
    {
        let text = method.as_str().unwrap_or_default();
        if !KNOWN_METHODS.contains(&text) {
            errors.push(format!("Unknown method \"{text}\"."));
        }
    }
    for key in ["port", "queryPort", "rconPort"] {
        let Some(value) = object.get(key) else {
            continue;
        };
        let port = value
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (1.0..=65535.0).contains(n))
            .map(|n| n as u64);
        let Some(port) = port else {
            errors.push(format!("{key} is not a valid port: {}", shown(Some(value))));
            continue;
        };
        match seen_ports.get(&port) {
            Some(clash) if Some(clash.as_str()) != name => {
                warnings.push(format!("{key} {port} is also used by \"{clash}\"."));
            }
            _ => {
                if let Some(text) = name {
                    seen_ports.insert(port, text.to_string());
                }
            }
        }
    }
    for key in ["workingDir", "installDir", "startScriptPath"] {
        if let Some(text) = object
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if !Path::new(text).exists() {
                warnings.push(format!("{key} does not exist: {text}"));
            }
        }
    }
    match (
        object.get("configPaths").and_then(Value::as_object),
        object.get("configPath").and_then(Value::as_str),
    ) {
        (Some(paths), _) => {
            for (label, p) in paths {
                if let Some(text) = p.as_str().filter(|s| !s.is_empty()) {
                    if !Path::new(text).exists() {
                        warnings.push(format!("config \"{label}\" missing: {text}"));
                    }
                }
            }
        }
        (None, Some(text)) if !text.is_empty() && !Path::new(text).exists() => {
            warnings.push(format!("config missing: {text}"));
        }
        _ => {}
    }
    (errors, warnings)
}

/// Node's `review`: what is ready, what needs attention and what is refused, against the servers already in the panel.
pub fn review(candidates: &[Value], existing: &[Value]) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let mut seen_names: HashSet<String> = existing
        .iter()
        .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    let mut seen_ports: HashMap<u64, String> = HashMap::new();
    for server in existing {
        let name = server
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        for key in ["port", "queryPort", "rconPort"] {
            if let Some(port) = server.get(key).and_then(Value::as_u64).filter(|p| *p != 0) {
                seen_ports.insert(port, name.clone());
            }
        }
    }
    let (mut ready, mut attention, mut rejected) = (Vec::new(), Vec::new(), Vec::new());
    for entry in candidates {
        let (errors, warnings) = validate(entry, &seen_names, &mut seen_ports);
        if !errors.is_empty() {
            let name = entry
                .get("name")
                .filter(|n| !n.is_null())
                .cloned()
                .unwrap_or_else(|| json!("(unnamed)"));
            rejected.push(json!({ "name": name, "errors": errors }));
            continue;
        }
        let name = entry["name"].as_str().unwrap_or_default().to_string();
        seen_names.insert(name.clone());
        if !warnings.is_empty() {
            attention.push(json!({ "name": name, "warnings": warnings }));
        }
        ready.push(entry.clone());
    }
    (ready, attention, rejected)
}

/// Node's `previewLegacyImport`: what importing the file would do, without writing.
pub fn preview(path: &Path, existing: &[Value]) -> Result<Value, String> {
    let candidates = read_servers_file(path)?;
    let (ready, attention, rejected) = review(&candidates, existing);
    let names: Vec<Value> = ready.iter().map(|e| e["name"].clone()).collect();
    Ok(json!({
        "source": path.to_string_lossy(),
        "found": candidates.len(),
        "ready": names,
        "needsAttention": attention,
        "rejected": rejected,
        "servers": ready,
    }))
}

/// The entries an import would add: all ready ones, or only those named in `only`.
pub fn chosen(preview: &Value, only: Option<&[Value]>) -> Vec<Value> {
    let ready = preview["servers"].as_array().cloned().unwrap_or_default();
    match only {
        None => ready,
        Some(names) => ready
            .into_iter()
            .filter(|s| names.contains(&s["name"]))
            .collect(),
    }
}

const SIGNATURES: [(&str, &[&str], &str); 9] = [
    ("ark", &["ShooterGame"], "ARK"),
    ("conan", &["ConanSandbox"], "Conan Exiles"),
    ("valheim", &["valheim_server.exe"], "Valheim"),
    ("enshrouded", &["enshrouded_server.exe"], "Enshrouded"),
    (
        "minecraft",
        &["variables.txt", "server.properties"],
        "Minecraft",
    ),
    ("Palword", &["PalServer.exe"], "Palworld"),
    ("rust", &["RustDedicated.exe"], "Rust"),
    ("7days", &["7DaysToDieServer.exe"], "7 Days to Die"),
    ("subsistence", &["Subsistence.exe"], "Subsistence"),
];

/// Node's `scanServersRoot`: one level down, suggestions only, never an addition.
pub fn scan(root: &Path, existing: &[Value]) -> Result<Value, String> {
    if !root.exists() {
        return Err(format!("No folder at {}", root.display()));
    }
    let known: HashSet<String> = existing
        .iter()
        .filter_map(|s| {
            let dir = s
                .get("workingDir")
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
                .or_else(|| s.get("installDir").and_then(Value::as_str))
                .unwrap_or_default();
            let trimmed = dir.trim_end_matches('\\').to_lowercase();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .collect();
    let mut entries: Vec<_> = std::fs::read_dir(root)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());
    let mut drafts = Vec::new();
    for entry in entries {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let dir = root.join(&name);
        let contents: HashSet<String> = std::fs::read_dir(&dir)
            .map(|items| {
                items
                    .filter_map(Result::ok)
                    .map(|i| i.file_name().to_string_lossy().to_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let hit = SIGNATURES
            .iter()
            .find(|(_, files, _)| files.iter().any(|m| contents.contains(&m.to_lowercase())));
        let Some((kind, _, label)) = hit else {
            continue;
        };
        let text = dir.to_string_lossy().into_owned();
        drafts.push(json!({
            "name": name,
            "type": kind,
            "gameLabel": label,
            "workingDir": text,
            "installDir": text,
            "alreadyManaged": known.contains(&text.to_lowercase()),
        }));
    }
    Ok(json!({ "root": root.to_string_lossy(), "drafts": drafts }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    const GOOD: &str = r#"
        // a legacy list
        export const SERVERS_TO_QUERY = [
            { name: "Alpha", method: "rcon", port: 7777, queryPort: 27015, rconPort: 27020, /* note */ },
            {"name": "Bravo A", "method": 'gamedig', port: 7780,},
        ];
    "#;

    #[test]
    fn reads_the_exported_array() {
        let list = parse_servers_to_query(GOOD).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["name"], json!("Alpha"));
        assert_eq!(list[0]["port"], json!(7777));
        assert_eq!(list[1]["name"], json!("Bravo A"));
    }

    #[test]
    fn refuses_what_is_not_a_literal() {
        for text in [
            "export const SERVERS_TO_QUERY = [{ name: makeName() }];",
            "export const SERVERS_TO_QUERY = [{ name: `tmpl` }];",
            "export const SERVERS_TO_QUERY = other;",
            "const SERVERS_TO_QUERY = [];",
            "export const OTHER = [];",
            "export const SERVERS_TO_QUERY = { name: 'x' };",
        ] {
            assert_eq!(
                parse_servers_to_query(text).unwrap_err(),
                NOT_EXPORTED,
                "{text}"
            );
        }
    }

    #[test]
    fn validation_refuses_and_warns_like_node() {
        let candidates = vec![
            json!({ "name": "Ok", "port": 9000 }),
            json!({ "name": "Ok", "port": 9001 }),
            json!({ "name": "Bad/Name" }),
            json!({ "name": "Bad2", "method": "ftp" }),
            json!({ "name": "Bad3", "port": 70000 }),
            json!({ "name": "Clash", "port": 9000 }),
        ];
        let (ready, attention, rejected) = review(&candidates, &[]);
        assert_eq!(ready.len(), 2);
        assert_eq!(rejected.len(), 4);
        assert_eq!(rejected[0]["errors"][0], json!("Duplicate name \"Ok\"."));
        assert_eq!(
            rejected[1]["errors"][0],
            json!("Invalid or missing name: \"Bad/Name\"")
        );
        assert_eq!(
            attention[0]["warnings"][0],
            json!("port 9000 is also used by \"Ok\".")
        );
    }

    #[test]
    fn scan_suggests_by_marker_file() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("Ark One");
        std::fs::create_dir_all(game.join("ShooterGame")).unwrap();
        std::fs::create_dir_all(dir.path().join("empty")).unwrap();
        std::fs::write(dir.path().join("loose.txt"), "x").unwrap();
        let result = scan(dir.path(), &[]).unwrap();
        let drafts = result["drafts"].as_array().unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0]["type"], json!("ark"));
        assert_eq!(drafts[0]["gameLabel"], json!("ARK"));
        assert_eq!(drafts[0]["alreadyManaged"], json!(false));
    }
}

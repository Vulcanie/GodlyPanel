//! The trash record (`meta.json`) written beside each trashed item. Node and Rust share the trash folder, so this
//! writes exactly what `JSON.stringify` writes for the same object, and reads what `JSON.parse` would accept.
//! The text is a record the panel wrote, so it is read defensively: any damage makes the record unreadable.

/// What a trash record says about the item it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashMeta {
    /// The path the item had, relative to the server folder, with `/` separators.
    pub original_path: String,
    /// When it was trashed, as an ISO 8601 UTC timestamp.
    pub deleted_at: String,
    /// `file`, `dir`, `link` or `other`.
    pub kind: String,
}

impl TrashMeta {
    /// The record text, with keys in the Node order.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"originalPath\":{},\"deletedAt\":{},\"type\":{}}}",
            json_string(&self.original_path),
            json_string(&self.deleted_at),
            json_string(&self.kind)
        )
    }

    /// Reads a record. `None` when the text is not JSON, is not an object, or lacks a string `originalPath` or
    /// `deletedAt`. A `type` that is not a string reads as `other`, as the Node reader does.
    pub fn from_json(text: &str) -> Option<TrashMeta> {
        let members = Parser::new(text).parse_document()?;
        let lookup = |key: &str| members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v);
        let original_path = match lookup("originalPath")? {
            Value::Str(s) => s.clone(),
            Value::Other => return None,
        };
        let deleted_at = match lookup("deletedAt")? {
            Value::Str(s) => s.clone(),
            Value::Other => return None,
        };
        let kind = match lookup("type") {
            Some(Value::Str(s)) => s.clone(),
            _ => "other".to_string(),
        };
        Some(TrashMeta {
            original_path,
            deleted_at,
            kind,
        })
    }
}

/// A string as `JSON.stringify` writes it: quoted, with the escapes JSON needs and everything else as is.
pub fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

enum Value {
    Str(String),
    Other,
}

/// A small strict JSON reader. It keeps string values and skips everything else.
struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn new(text: &str) -> Parser {
        Parser {
            chars: text.chars().collect(),
            pos: 0,
        }
    }

    fn parse_document(&mut self) -> Option<Vec<(String, Value)>> {
        let members = self.object()?;
        self.skip_ws();
        if self.pos == self.chars.len() {
            Some(members)
        } else {
            None
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, expected: char) -> Option<()> {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    /// `{ members }`, returning the key and value of each member in order.
    fn object(&mut self) -> Option<Vec<(String, Value)>> {
        self.eat('{')?;
        let mut members = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Some(members);
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.eat(':')?;
            self.skip_ws();
            let value = self.value()?;
            members.push((key, value));
            self.skip_ws();
            match self.peek()? {
                ',' => self.pos += 1,
                '}' => {
                    self.pos += 1;
                    return Some(members);
                }
                _ => return None,
            }
        }
    }

    fn value(&mut self) -> Option<Value> {
        match self.peek()? {
            '"' => self.string().map(Value::Str),
            '{' => self.object().map(|_| Value::Other),
            '[' => self.array().map(|_| Value::Other),
            't' => self.literal("true"),
            'f' => self.literal("false"),
            'n' => self.literal("null"),
            '-' | '0'..='9' => self.number(),
            _ => None,
        }
    }

    fn array(&mut self) -> Option<()> {
        self.eat('[')?;
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Some(());
        }
        loop {
            self.skip_ws();
            self.value()?;
            self.skip_ws();
            match self.peek()? {
                ',' => self.pos += 1,
                ']' => {
                    self.pos += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    fn literal(&mut self, word: &str) -> Option<Value> {
        for expected in word.chars() {
            if self.peek()? != expected {
                return None;
            }
            self.pos += 1;
        }
        Some(Value::Other)
    }

    fn number(&mut self) -> Option<Value> {
        let start = self.pos;
        while matches!(self.peek(), Some('0'..='9' | '-' | '+' | '.' | 'e' | 'E')) {
            self.pos += 1;
        }
        if self.pos == start {
            None
        } else {
            Some(Value::Other)
        }
    }

    fn string(&mut self) -> Option<String> {
        if self.peek()? != '"' {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let c = self.peek()?;
            self.pos += 1;
            match c {
                '"' => return Some(out),
                '\\' => {
                    let escape = self.peek()?;
                    self.pos += 1;
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let high = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&high) {
                                // A high surrogate must be followed by a low one.
                                if self.peek()? != '\\' {
                                    return None;
                                }
                                self.pos += 1;
                                if self.peek()? != 'u' {
                                    return None;
                                }
                                self.pos += 1;
                                let low = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&low) {
                                    return None;
                                }
                                0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
                            } else {
                                high
                            };
                            out.push(char::from_u32(code)?);
                        }
                        _ => return None,
                    }
                }
                c if (c as u32) < 0x20 => return None,
                c => out.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let digit = self.peek()?.to_digit(16)?;
            value = value * 16 + digit;
            self.pos += 1;
        }
        Some(value)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn sample() -> TrashMeta {
        TrashMeta {
            original_path: "world/level \"x\".dat".to_string(),
            deleted_at: "2026-11-18T10:00:00.000Z".to_string(),
            kind: "file".to_string(),
        }
    }

    #[test]
    fn round_trips() {
        let meta = sample();
        assert_eq!(TrashMeta::from_json(&meta.to_json()), Some(meta.clone()));
        assert_eq!(
            meta.to_json(),
            "{\"originalPath\":\"world/level \\\"x\\\".dat\",\"deletedAt\":\"2026-11-18T10:00:00.000Z\",\"type\":\"file\"}"
        );
    }

    #[test]
    fn reads_what_node_writes_for_control_characters_and_unicode() {
        let text = "{\"originalPath\":\"a\\u0001\\n\\u00e9\\ud83d\\ude00\",\"deletedAt\":\"t\",\"type\":\"dir\"}";
        let meta = TrashMeta::from_json(text).expect("parses");
        assert_eq!(meta.original_path, "a\u{1}\n\u{e9}\u{1F600}");
        assert_eq!(meta.kind, "dir");
    }

    #[test]
    fn json_string_escapes_like_javascript() {
        assert_eq!(
            json_string("a\u{1f}\u{8}\u{c}\r\t\\\""),
            "\"a\\u001f\\b\\f\\r\\t\\\\\\\"\""
        );
        assert_eq!(json_string("é"), "\"é\"");
    }

    #[test]
    fn missing_type_reads_as_other_and_extra_keys_are_ignored() {
        let text = " { \"originalPath\" : \"x\", \"deletedAt\": \"t\", \"extra\": [1, {\"a\": null}, true], \"type\": 4 } ";
        let meta = TrashMeta::from_json(text).expect("parses");
        assert_eq!(meta.kind, "other");
        assert_eq!(meta.original_path, "x");
    }

    #[test]
    fn last_duplicate_key_wins_like_javascript() {
        let text = "{\"originalPath\":\"first\",\"originalPath\":\"second\",\"deletedAt\":\"t\"}";
        assert_eq!(
            TrashMeta::from_json(text).expect("parses").original_path,
            "second"
        );
    }

    #[test]
    fn damaged_records_are_none() {
        for text in [
            "",
            "not json",
            "[]",
            "{}",
            "{\"originalPath\":\"x\"}",
            "{\"originalPath\":5,\"deletedAt\":\"t\"}",
            "{\"originalPath\":\"x\",\"deletedAt\":\"t\"} trailing",
            "{\"originalPath\":\"x\",\"deletedAt\":\"t\",}",
            "{\"originalPath\":\"x\nbreak\",\"deletedAt\":\"t\"}",
            "{\"originalPath\":\"\\q\",\"deletedAt\":\"t\"}",
            "{\"originalPath\":\"\\ud800\",\"deletedAt\":\"t\"}",
            "{\"originalPath\":\"x\",\"deletedAt\":\"t\",\"n\":tru}",
        ] {
            assert!(
                TrashMeta::from_json(text).is_none(),
                "{text:?} should not read"
            );
        }
    }
}

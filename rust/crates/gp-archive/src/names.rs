use crate::error::ArchiveError;

const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

const WINDOWS_FORBIDDEN_CHARS: [char; 6] = ['<', '>', '"', '|', '?', '*'];

/// Windows-1252 for bytes 0x80 to 0x9F. Every other byte maps to the code point of the same value (Latin-1).
const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// Decodes a legacy (non UTF-8) name as Windows-1252, the code page older zip tools write on Windows.
pub fn decode_legacy_name(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| {
            if (0x80..0xA0).contains(&b) {
                CP1252_HIGH[usize::from(b - 0x80)]
            } else {
                char::from(b)
            }
        })
        .collect()
}

/// UTF-8 when the bytes are valid UTF-8, otherwise Windows-1252.
pub(crate) fn decode_name(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_legacy_name(bytes),
    }
}

/// Checks one entry name and returns its normal path components below the extraction folder.
///
/// Backslashes are read as separators, as tarZip.js does. An empty result means the name is the archive root
/// (`""`, `"./"`), which holds nothing to write. Refused: NUL and other control characters, absolute paths, drive
/// letters and UNC paths, `..` at any depth, colons (alternate streams and drives), Windows-forbidden characters,
/// trailing dots or spaces, and the reserved device names (CON, NUL, COM1 ...). These last rules apply on every host,
/// so an archive is judged the same on Linux as on Windows.
pub fn validate_entry_name(raw: &str) -> Result<Vec<String>, ArchiveError> {
    let fail = |reason: &'static str| ArchiveError::UnsafeName {
        name: raw.to_owned(),
        reason,
    };
    if raw.chars().any(char::is_control) {
        return Err(fail("control character in name"));
    }
    let normal = raw.replace('\\', "/");
    if normal.starts_with('/') {
        return Err(fail("absolute path"));
    }
    let bytes = normal.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(fail("drive letter"));
    }
    let mut parts = Vec::new();
    for part in normal.split('/') {
        match part {
            "" | "." => continue,
            ".." => return Err(fail("parent directory reference")),
            _ => {}
        }
        if part.contains(':') {
            return Err(fail("colon in name"));
        }
        if part.contains(&WINDOWS_FORBIDDEN_CHARS[..]) {
            return Err(fail("character not allowed in Windows names"));
        }
        if part.ends_with('.') || part.ends_with(' ') {
            return Err(fail("name ends with a dot or space"));
        }
        let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
        if RESERVED_DEVICE_NAMES.contains(&stem.as_str()) {
            return Err(fail("reserved Windows device name"));
        }
        parts.push(part.to_owned());
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_escapes_and_accepts_plain_names() {
        for bad in [
            "../evil",
            "..\\evil",
            "a/../../b",
            "/abs",
            "\\\\server\\share",
            "C:\\x",
            "c:x",
            "a:b",
            "CON",
            "nul.txt",
            "com3.log",
            "x.",
            "x ",
            "bad\0name",
            "a<b",
            "tab\tname",
        ] {
            assert!(
                validate_entry_name(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
        assert_eq!(
            validate_entry_name("world/region/r.0.0.mca").ok(),
            Some(vec!["world".into(), "region".into(), "r.0.0.mca".into()])
        );
        assert_eq!(
            validate_entry_name("a\\b/./c").ok(),
            Some(vec!["a".into(), "b".into(), "c".into()])
        );
        assert_eq!(validate_entry_name("./").ok(), Some(vec![]));
    }

    #[test]
    fn decodes_windows_1252() {
        assert_eq!(decode_legacy_name(b"caf\xe9 \x80"), "caf\u{e9} \u{20ac}");
    }
}

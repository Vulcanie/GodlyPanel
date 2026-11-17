//! Crash-safe JSON files. Mirrors `src/server/util/atomicJson.js`: tab-indented
//! output with a trailing newline, a temp file beside the target, fsync, the
//! previous version kept as `.bak`, then rename over the target.

use gp_core::error::Error;
use serde::Serialize;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Write `value` to `path` atomically. Parent directories are created as needed.
pub fn write_json_atomic(path: &Path, value: &Value) -> Result<(), Error> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir).map_err(|err| Error::io(err, dir))?;

    let mut bytes = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"\t");
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
    value
        .serialize(&mut serializer)
        .map_err(|err| Error::Json(err.to_string()))?;
    bytes.push(b'\n');

    let tmp = with_suffix(path, ".tmp");
    let written = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()
    })();
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(Error::io(err, &tmp));
    }

    // Keep the previous version. Best effort: a first write has nothing to copy.
    let _ = fs::copy(path, with_suffix(path, ".bak"));

    if let Err(err) = replace_file(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(Error::io(err, path));
    }
    Ok(())
}

/// Rename `tmp` over `target`. On Windows a rename onto an existing file can
/// fail (for example while another program has it open), so if the first try
/// fails and the target exists, remove it and try once more.
fn replace_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(_) if target.exists() => {
            fs::remove_file(target)?;
            fs::rename(tmp, target)
        }
        Err(err) => Err(err),
    }
}

/// Read a JSON file. A missing file is `Ok(None)`. Key order and unknown
/// fields are kept, because the `Value` is an order-preserving map.
pub fn read_json(path: &Path) -> Result<Option<Value>, Error> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|err| Error::Json(format!("{}: {err}", path.display()))),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Error::io(err, path)),
    }
}

/// Like [`read_json`], but a file that exists and is damaged falls back to the
/// last good copy, `<path>.bak`, as the Node `readJson(..., { strict: true })`
/// does for accounts, secrets, servers and settings. With no usable copy the
/// parse error is returned, so a damaged store is never read as "empty".
pub fn read_json_strict(path: &Path) -> Result<Option<Value>, Error> {
    match read_json(path) {
        Err(Error::Json(first)) => match read_json(&with_suffix(path, ".bak")) {
            Ok(Some(good)) => Ok(Some(good)),
            _ => Err(Error::Json(first)),
        },
        other => other,
    }
}

/// `path` with `suffix` appended to the file name, e.g. `config.json` + `.tmp`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.json");
        let value =
            json!({ "name": "panel", "count": 3, "tags": ["a", "b"], "nested": { "ok": true } });
        write_json_atomic(&path, &value).unwrap();
        assert_eq!(read_json(&path).unwrap(), Some(value));
    }

    #[test]
    fn output_format_matches_node() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.json");
        write_json_atomic(&path, &json!({ "a": { "b": [1, 2] }, "empty": {} })).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "{\n\t\"a\": {\n\t\t\"b\": [\n\t\t\t1,\n\t\t\t2\n\t\t]\n\t},\n\t\"empty\": {}\n}\n"
        );
    }

    #[test]
    fn order_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("order.json");
        let text = "{\n\t\"zeta\": 1,\n\t\"alpha\": 2,\n\t\"mid\": 3\n}\n";
        fs::write(&path, text).unwrap();
        let value = read_json(&path).unwrap().unwrap();
        write_json_atomic(&path, &value).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn unknown_fields_survive_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.json");
        fs::write(&path, r#"{"known": 1, "futureField": {"x": [true, null]}}"#).unwrap();
        let mut value = read_json(&path).unwrap().unwrap();
        value["known"] = json!(2);
        write_json_atomic(&path, &value).unwrap();
        let back = read_json(&path).unwrap().unwrap();
        assert_eq!(back["known"], 2);
        assert_eq!(back["futureField"], json!({"x": [true, null]}));
    }

    #[test]
    fn missing_file_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_json(&dir.path().join("nope.json")).unwrap(), None);
    }

    #[test]
    fn invalid_json_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.json");
        fs::write(&path, "{ broken").unwrap();
        assert!(matches!(read_json(&path), Err(Error::Json(_))));
    }

    #[test]
    fn strict_read_falls_back_to_bak_when_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("users.json");
        write_json_atomic(&path, &json!({ "v": 1 })).unwrap();
        write_json_atomic(&path, &json!({ "v": 2 })).unwrap();
        fs::write(&path, "{ broken").unwrap();
        assert!(read_json(&path).is_err());
        assert_eq!(read_json_strict(&path).unwrap(), Some(json!({ "v": 1 })));
    }

    #[test]
    fn strict_read_errors_when_damaged_without_bak() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("users.json");
        fs::write(&path, "{ broken").unwrap();
        assert!(matches!(read_json_strict(&path), Err(Error::Json(_))));
    }

    #[test]
    fn replaces_existing_and_keeps_bak_and_no_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        write_json_atomic(&path, &json!({ "v": 1 })).unwrap();
        write_json_atomic(&path, &json!({ "v": 2 })).unwrap();
        assert_eq!(read_json(&path).unwrap(), Some(json!({ "v": 2 })));
        assert_eq!(
            read_json(&with_suffix(&path, ".bak")).unwrap(),
            Some(json!({ "v": 1 }))
        );
        assert!(!with_suffix(&path, ".tmp").exists());
    }

    #[test]
    fn creates_missing_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("b").join("c.json");
        write_json_atomic(&path, &json!([1])).unwrap();
        assert_eq!(read_json(&path).unwrap(), Some(json!([1])));
    }
}

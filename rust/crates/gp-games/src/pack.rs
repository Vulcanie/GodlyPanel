//! A game pack file as a dynamic value: TOML parsed with its key order kept (JS object key order matters for some
//! pack fields), and the error for a pack that does not load.

use std::fmt;

use serde_json::{Map, Number, Value};

use crate::validate::validate_pack;

/// A pack that does not load, with the same wording as `PackError` in packs.js.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackError {
    pub file: String,
    pub problems: Vec<String>,
}

impl PackError {
    pub fn new(file: &str, problems: Vec<String>) -> Self {
        Self {
            file: file.to_string(),
            problems,
        }
    }
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Game pack {}: {}", self.file, self.problems.join("; "))
    }
}

impl std::error::Error for PackError {}

/// Parse and validate one pack file. Returns the pack as a value, or the problems it has.
pub fn parse_pack(text: &str, file: &str) -> Result<Value, PackError> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| {
        PackError::new(file, vec![format!("not valid TOML: {}", e.message())])
    })?;
    let value = toml_to_json(toml::Value::Table(table));
    let problems = validate_pack(&value);
    if problems.is_empty() {
        Ok(value)
    } else {
        Err(PackError::new(file, problems))
    }
}

/// TOML as JSON, keeping table key order. Dates become their text (JS would hold a Date).
pub fn toml_to_json(v: toml::Value) -> Value {
    match v {
        toml::Value::String(s) => Value::String(s),
        toml::Value::Integer(i) => Value::from(i),
        toml::Value::Float(f) => Number::from_f64(f).map_or(Value::Null, Value::Number),
        toml::Value::Boolean(b) => Value::Bool(b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(a) => Value::Array(a.into_iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => Value::Object(
            t.into_iter()
                .map(|(k, v)| (k, toml_to_json(v)))
                .collect::<Map<_, _>>(),
        ),
    }
}

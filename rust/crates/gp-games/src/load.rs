//! Loading the game packs of a folder: every `*.toml`, sorted by file name, each validated, game ids unique.

use std::fmt;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::js::{get, to_js_string};
use crate::pack::{parse_pack, PackError};

/// A loaded pack: its game id, its file name, and the pack value.
#[derive(Debug, Clone)]
pub struct Pack {
    pub id: String,
    pub file: String,
    pub value: Value,
}

/// Why a folder of packs did not load.
#[derive(Debug)]
pub enum LoadError {
    Io {
        path: String,
        source: std::io::Error,
    },
    Pack(PackError),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Io { path, source } => write!(f, "cannot read {path}: {source}"),
            LoadError::Pack(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<PackError> for LoadError {
    fn from(e: PackError) -> Self {
        LoadError::Pack(e)
    }
}

/// Every `*.toml` in `dir`, by file name, each parsed and validated. Fails on the first invalid pack or a duplicate id.
pub fn load_all_packs(dir: &Path) -> Result<Vec<Pack>, LoadError> {
    let io = |path: &Path| {
        let path = path.display().to_string();
        move |source| LoadError::Io {
            path: path.clone(),
            source,
        }
    };
    let mut names: Vec<String> = fs::read_dir(dir)
        .map_err(io(dir))?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".toml"))
        .collect();
    names.sort();
    let mut packs: Vec<Pack> = Vec::with_capacity(names.len());
    for name in names {
        let path = dir.join(&name);
        let text = fs::read_to_string(&path).map_err(io(&path))?;
        let value = parse_pack(&text, &name)?;
        let id = to_js_string(get(get(Some(&value), "game"), "id"));
        if packs.iter().any(|p| p.id == id) {
            return Err(LoadError::Pack(PackError::new(
                &name,
                vec![format!("game id {id} is used twice")],
            )));
        }
        packs.push(Pack {
            id,
            file: name,
            value,
        });
    }
    Ok(packs)
}

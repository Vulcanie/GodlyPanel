//! The checks `validatePack` runs on a parsed pack (src/server/games/packs.js), in the same order, with the same
//! problem text. The schema is open-ended, so the checks work on the dynamic value, with JS semantics where they matter.

use std::collections::HashSet;

use serde_json::Value;

use crate::js::{
    arr, as_integer, as_list, entries_of, get, is_array, is_nonempty_str, is_obj, is_str,
    js_greater, json_text, or_empty, str_of, strict_eq, to_js_string, trim, truthy,
};
use crate::pattern::JsRegex;

/// The schema version a pack must declare.
pub const SCHEMA_VERSION: u32 = 1;
/// Names the panel supplies for every server, usable in templates without declaring a field.
pub const BUILTINS: [&str; 4] = ["name", "installDir", "steamCmdExe", "slug"];
/// The download resolvers a pack may name in `[install.web]`.
pub const WEB_RESOLVERS: [&str; 2] = ["mojangServerJar", "terrariaServerZip"];

const OSES: [&str; 2] = ["windows", "linux"];
const FIELD_TYPES: [&str; 6] = ["text", "password", "int", "bool", "enum", "ids"];
const FILTERS: [&str; 2] = ["json", "xml"];
const INSTALL_STEP_TYPES: [(&str, &[&str]); 5] = [
    ("copy_if_missing", &["from", "to"]),
    ("ini_set", &["path", "section", "set"]),
    ("line_set", &["path", "set"]),
    ("web_install", &["resolver", "file_name"]),
    ("workshop_download", &["app_id", "ids", "to", "layout"]),
];
const WORKSHOP_LAYOUTS: [&str; 2] = ["vpk", "folder"];
const WEB_KINDS: [&str; 2] = ["file", "zip"];
const EXTRA_KINDS: [&str; 1] = ["msi"];
const ENTRY_KEYS: [&str; 8] = [
    "start_script",
    "config_path",
    "config_paths",
    "session_name",
    "query_port",
    "server_password",
    "working_dir",
    "extra",
];
/// Server-entry keys the panel sets itself; `[entry.extra]` may not override them.
const ENTRY_RESERVED: [&str; 17] = [
    "name",
    "type",
    "method",
    "host",
    "port",
    "queryPort",
    "sessionName",
    "serverPassword",
    "configPath",
    "configPaths",
    "startScriptPath",
    "workingDir",
    "processName",
    "steamCmdPath",
    "installDir",
    "updateAppId",
    "autoUpdate",
];
const MOD_ADAPTERS: [&str; 4] = ["folder", "workshop", "thunderstore", "script-ids"];
const MOD_LOADERS: [&str; 4] = ["forge", "fabric", "quilt", "neoforge"];
/// Keys a mods block may carry: the ones the panel reads, and the extra ones it allows.
const MOD_KEYS: [&str; 12] = [
    "adapter",
    "label",
    "dir",
    "accepts",
    "sources",
    "loader",
    "gameVersionFrom",
    "note",
    "appId",
    "community",
    "framework",
    "flag",
];
const DIR_ADAPTERS: [&str; 3] = ["folder", "workshop", "thunderstore"];

/// Problems with a parsed pack, in the order `validatePack` reports them. Empty when the pack is valid.
pub fn validate_pack(pack: &Value) -> Vec<String> {
    if !matches!(pack, Value::Object(_)) {
        return vec!["not a table".to_string()];
    }
    let root = Some(pack);
    let mut ck = Checks::default();
    for b in BUILTINS {
        ck.known.insert(b.to_string());
    }
    if !matches!(get(root, "schema"), Some(Value::Number(n)) if n.as_f64() == Some(f64::from(SCHEMA_VERSION)))
    {
        ck.bad.push(format!("schema must be {SCHEMA_VERSION}"));
    }

    let game = get(root, "game");
    if !is_obj(game) {
        ck.bad.push("[game] is missing".to_string());
    } else {
        if !valid_game_id(&or_empty(get(game, "id"))) {
            ck.bad
                .push("game.id must be lowercase letters, digits and dashes".to_string());
        }
        for k in ["name", "type", "method"] {
            if !is_nonempty_str(get(game, k)) {
                ck.bad.push(format!("game.{k} is required"));
            }
        }
    }

    let fields_v = get(root, "field");
    let ports_v = get(root, "port");
    if fields_v.is_some() && !is_array(fields_v) {
        ck.bad
            .push("[[field]] must be an array of tables".to_string());
    }
    if ports_v.is_some() && !is_array(ports_v) {
        ck.bad
            .push("[[port]] must be an array of tables".to_string());
    }
    let fields = arr(fields_v);
    let ports = arr(ports_v);

    for f in fields {
        if !is_obj(Some(f)) || !key_ok(get(Some(f), "key")) {
            ck.bad
                .push("every field needs a key like sessionName".to_string());
            continue;
        }
        let key = to_js_string(get(Some(f), "key"));
        ck.field(f, &key);
    }

    for p in ports {
        if !is_obj(Some(p)) || !key_ok(get(Some(p), "key")) {
            ck.bad
                .push("every port needs a key like queryPort".to_string());
            continue;
        }
        let key = to_js_string(get(Some(p), "key"));
        ck.reserve(&key);
        let default = get(Some(p), "default");
        if !in_range(default, 1.0, 65535.0) {
            ck.bad
                .push(format!("port {key}: default must be 1 to 65535"));
        }
        for k in ["min", "max"] {
            let v = get(Some(p), k);
            if v.is_some() && !in_range(v, 1.0, 65535.0) {
                ck.bad.push(format!("port {key}: {k} must be 1 to 65535"));
            }
        }
        let proto = as_list(get(Some(p), "proto"));
        if !(!proto.is_empty()
            && proto
                .iter()
                .all(|x| matches!(str_of(Some(x)), Some("udp" | "tcp"))))
        {
            ck.bad.push(format!(
                "port {key}: proto must be udp, tcp or a list of them"
            ));
        }
    }

    let derives_v = get(root, "derive");
    if derives_v.is_some() && !is_array(derives_v) {
        ck.bad
            .push("[[derive]] must be an array of tables".to_string());
    }
    for d in arr(derives_v) {
        if !is_obj(Some(d)) || !key_ok(get(Some(d), "key")) {
            ck.bad
                .push("every derive needs a key like steamPort".to_string());
            continue;
        }
        let key = to_js_string(get(Some(d), "key"));
        let from = get(Some(d), "from");
        if !ck.known_has(from) {
            ck.bad.push(format!(
                "derive {key}: from names unknown key {}",
                to_js_string(from)
            ));
        }
        if as_integer(get(Some(d), "add")).is_none() {
            ck.bad.push(format!("derive {key}: add must be an integer"));
        }
        ck.reserve(&key);
    }

    for f in fields {
        let default_from = get(Some(f), "default_from");
        if is_obj(Some(f)) && default_from.is_some() && !ck.known_has(default_from) {
            ck.bad.push(format!(
                "field {}: default_from names unknown key {}",
                to_js_string(get(Some(f), "key")),
                to_js_string(default_from)
            ));
        }
    }

    for (i, c) in arr(get(root, "compose")).iter().enumerate() {
        if !is_obj(Some(c)) || !key_ok(get(Some(c), "key")) {
            ck.bad.push(format!("compose[{i}] needs a key"));
            continue;
        }
        let key = to_js_string(get(Some(c), "key"));
        ck.cond(&format!("compose {key}"), Some(c), false);
        ck.template(&format!("compose {key}.text"), get(Some(c), "text"), &[]);
        ck.reserve(&key);
    }

    let launch = get(root, "launch");
    if !is_obj(launch) {
        ck.bad.push("[launch] is missing".to_string());
    } else {
        if let Some(p) = rel_problem_or_empty(get(launch, "cwd")) {
            ck.bad.push(format!("launch.cwd {p}"));
        }
        let has_exe = OSES
            .iter()
            .any(|os| is_obj(get(launch, os)) && is_str(get(get(launch, os), "exe")));
        if !has_exe && !is_str(get(launch, "exe")) {
            ck.bad
                .push("launch needs an exe (launch.exe or launch.<os>.exe)".to_string());
        }
        for os in OSES {
            let table = get(launch, os);
            if table.is_none() {
                continue;
            }
            if !is_obj(table) {
                ck.bad.push(format!("launch.{os} must be a table"));
                continue;
            }
            let exe = get(table, "exe").filter(|v| !v.is_null());
            if let Some(p) = exe.and_then(|v| rel_problem(Some(v))) {
                ck.bad.push(format!("launch.{os}.exe {p}"));
            }
            for a in arr(get(table, "args")) {
                ck.template(&format!("launch.{os}.args"), Some(a), &[]);
            }
        }
        for (i, a) in arr(get(launch, "args")).iter().enumerate() {
            if is_str(Some(a)) {
                ck.template("launch.args", Some(a), &[]);
            } else {
                if !is_obj(Some(a)) {
                    ck.bad.push(format!(
                        "launch.args[{i}] must be a string or {{ when|unless, arg }}"
                    ));
                } else {
                    ck.cond(&format!("launch.args[{i}]"), Some(a), true);
                }
                for t in as_list(get(Some(a), "arg")) {
                    ck.template(&format!("launch.args[{i}].arg"), Some(t), &[]);
                }
            }
        }
        for (i, c) in arr(get(launch, "args_if")).iter().enumerate() {
            if !is_obj(Some(c)) {
                ck.bad.push(format!("launch.args_if[{i}] must be a table"));
            } else {
                ck.cond(&format!("launch.args_if[{i}]"), Some(c), true);
            }
            for a in as_list(get(Some(c), "arg")) {
                ck.template(&format!("launch.args_if[{i}].arg"), Some(a), &[]);
            }
        }
        for (k, v) in entries_of(get(launch, "env")) {
            ck.template(&format!("launch.env.{k}"), Some(v), &[]);
        }
    }

    for (i, c) in arr(get(root, "config_file")).iter().enumerate() {
        let at = format!("config_file[{i}]");
        ck.cond(&at, Some(c), false);
        let final_newline = get(Some(c), "final_newline");
        if final_newline.is_some() && !matches!(final_newline, Some(Value::Bool(_))) {
            ck.bad
                .push(format!("{at}.final_newline must be true or false"));
        }
        let path = get(Some(c), "path");
        let pp = match str_of(path) {
            Some(s) => rel_problem_str(&replace_groups(s, "x")),
            None => rel_problem(path),
        };
        if pp.is_some() || str_of(path) == Some("") {
            ck.bad
                .push(format!("{at}.path {}", pp.unwrap_or("is required")));
        }
        if is_str(path) {
            ck.template(&format!("{at}.path"), path, &[]);
        }
        match str_of(get(Some(c), "kind")) {
            Some("lines") => {
                let lines = get(Some(c), "lines");
                if !matches!(lines, Some(Value::Array(a)) if !a.is_empty()) {
                    ck.bad.push(format!("{at}.lines is required"));
                }
                for (j, ln) in arr(lines).iter().enumerate() {
                    let each = if is_obj(Some(ln)) {
                        get(Some(ln), "each")
                    } else {
                        None
                    };
                    let each_ok = is_str(each)
                        && fields.iter().any(|f| {
                            strict_eq(get(Some(f), "key"), each)
                                && str_of(get(Some(f), "type")) == Some("ids")
                        });
                    if each.is_some() && !each_ok {
                        ck.bad
                            .push(format!("{at}.lines[{j}].each must name an ids field"));
                    }
                    let text = if is_str(Some(ln)) {
                        Some(ln)
                    } else {
                        get(Some(ln), "text")
                    };
                    let extra: &[&str] = if each.is_some() { &["item"] } else { &[] };
                    ck.template(&format!("{at}.lines[{j}]"), text, extra);
                    if is_obj(Some(ln)) {
                        ck.cond(&format!("{at}.lines[{j}]"), Some(ln), false);
                        let sep = get(Some(ln), "sep");
                        if sep.is_some() && !is_str(sep) {
                            ck.bad.push(format!("{at}.lines[{j}].sep must be a string"));
                        }
                    }
                }
            }
            Some("ini") => {
                if !is_str(get(Some(c), "section")) {
                    ck.bad.push(format!("{at}.section is required"));
                }
                let defaults = get(Some(c), "defaults");
                if !is_obj(defaults) {
                    ck.bad.push(format!("{at}.defaults is required"));
                } else {
                    for (k, v) in entries_of(defaults) {
                        if !is_str(Some(v)) {
                            ck.bad.push(format!("{at}.defaults.{k} must be a string"));
                        }
                    }
                }
            }
            _ => ck.bad.push(format!("{at}.kind must be ini or lines")),
        }
    }

    for (i, b) in arr(get(root, "backup")).iter().enumerate() {
        let at = format!("backup[{i}]");
        if let Some(fp) = get(Some(b), "from_property") {
            if !is_obj(Some(fp)) {
                ck.bad.push(format!("{at}.from_property must be a table"));
            } else {
                let file = get(Some(fp), "file");
                let pf = rel_problem(file);
                if pf.is_some() || str_of(file) == Some("") {
                    ck.bad.push(format!(
                        "{at}.from_property.file {}",
                        pf.unwrap_or("is required")
                    ));
                }
                for k in ["key", "default"] {
                    if !is_nonempty_str(get(Some(fp), k)) {
                        ck.bad.push(format!("{at}.from_property.{k} is required"));
                    }
                }
                let suffix = get(Some(fp), "suffix");
                if suffix.is_some() && !is_str(suffix) {
                    ck.bad
                        .push(format!("{at}.from_property.suffix must be a string"));
                }
            }
            if get(Some(b), "path").is_some() {
                ck.bad.push(format!("{at} has both path and from_property"));
            }
            continue;
        }
        let path = get(Some(b), "path");
        let pp = rel_problem(path);
        if pp.is_some() || str_of(path) == Some("") {
            ck.bad
                .push(format!("{at}.path {}", pp.unwrap_or("is required")));
        }
    }

    for (i, l) in arr(get(root, "log")).iter().enumerate() {
        let path = get(Some(l), "path");
        let pp = rel_problem(path);
        if pp.is_some() || str_of(path) == Some("") {
            ck.bad
                .push(format!("log[{i}].path {}", pp.unwrap_or("is required")));
        }
        if !matches!(str_of(get(Some(l), "kind")), Some("dir" | "file")) {
            ck.bad.push(format!("log[{i}].kind must be dir or file"));
        }
    }

    if is_obj(game) {
        for k in ["process_name", "window_mode", "launch_options"] {
            let v = get(game, k);
            if v.is_some() && !is_str(v) {
                ck.bad.push(format!("game.{k} must be a string"));
            }
        }
        for k in ["requires_eula", "hidden"] {
            let v = get(game, k);
            if v.is_some() && !matches!(v, Some(Value::Bool(_))) {
                ck.bad.push(format!("game.{k} must be true or false"));
            }
        }
        let description = get(game, "description");
        if description.is_some() && !is_str(description) {
            ck.bad.push("game.description must be a string".to_string());
        }
    }

    if let Some(en) = get(root, "entry") {
        ck.entry(en);
    }

    if let Some(m) = get(root, "mods") {
        for msg in mod_block_problems(m) {
            ck.bad.push(format!("mods: {msg}"));
        }
    }

    let install = get(root, "install");
    if is_obj(install) {
        if let Some(w) = get(install, "web") {
            ck.bad.extend(web_problems(w));
        }
        for k in ["branch", "update_mod"] {
            let v = get(install, k);
            if v.is_some() && !is_str(v) {
                ck.bad.push(format!("install.{k} must be a string"));
            }
        }
        let depot = get(install, "linux_depot");
        if depot.is_some() && str_of(depot) != Some("windows") {
            ck.bad
                .push("install.linux_depot must be \"windows\"".to_string());
        }
        let eb = get(install, "estimated_bytes");
        if eb.is_some() && !as_integer(eb).is_some_and(|n| n > 0.0) {
            ck.bad
                .push("install.estimated_bytes must be a positive integer".to_string());
        }
    }

    for (i, b) in arr(get(root, "backup")).iter().enumerate() {
        let exclude = get(Some(b), "exclude");
        let ok = is_array(exclude) && arr(exclude).iter().all(|e| is_str(Some(e)));
        if exclude.is_some() && !ok {
            ck.bad
                .push(format!("backup[{i}].exclude must be a list of strings"));
        }
    }

    for (i, p) in arr(get(root, "implicit_port")).iter().enumerate() {
        if as_integer(get(Some(p), "offset")).is_none() || !is_str(get(Some(p), "label")) {
            ck.bad.push(format!(
                "implicit_port[{i}] needs an integer offset and a label"
            ));
        }
    }

    if let Some(ui) = get(root, "ui") {
        ck.bad.extend(ui_problems(ui));
    }

    for (i, w) in arr(get(root, "warning")).iter().enumerate() {
        if !is_obj(Some(w)) {
            ck.bad.push(format!("warning[{i}] must be a table"));
        } else {
            ck.cond(&format!("warning[{i}]"), Some(w), false);
            ck.template(&format!("warning[{i}].text"), get(Some(w), "text"), &[]);
        }
    }

    if let Some(st) = get(root, "stop") {
        if !is_obj(Some(st)) {
            ck.bad.push("[stop] must be a table".to_string());
        } else {
            if !ck.known_has(get(Some(st), "telnet_port")) || !is_str(get(Some(st), "telnet_port"))
            {
                ck.bad
                    .push("stop.telnet_port must name a port or field key".to_string());
            }
            let command = get(Some(st), "telnet_command");
            let one_line = match str_of(command) {
                Some(s) => !trim(s).is_empty() && !s.chars().any(|c| (c as u32) <= 0x1f),
                None => false,
            };
            if !one_line {
                ck.bad
                    .push("stop.telnet_command must be one line of text".to_string());
            }
        }
    }

    for (i, st) in arr(get(root, "install_step")).iter().enumerate() {
        let at = format!("install_step[{i}]");
        let step_type = str_of(get(Some(st), "type"));
        let need = INSTALL_STEP_TYPES
            .iter()
            .find(|(t, _)| Some(*t) == step_type)
            .map(|(_, n)| *n);
        let Some(need) = need else {
            ck.bad.push(format!(
                "{at}.type must be one of copy_if_missing, ini_set, line_set, web_install, workshop_download"
            ));
            continue;
        };
        ck.cond(&at, Some(st), false);
        for k in need {
            if get(Some(st), k).is_none() {
                ck.bad.push(format!("{at}.{k} is required"));
            }
        }
        for k in ["path", "from", "to", "guard"] {
            let v = get(Some(st), k);
            if v.is_some() {
                if let Some(pp) = rel_problem(v) {
                    ck.bad.push(format!("{at}.{k} {pp}"));
                }
            }
        }
        match step_type {
            Some("workshop_download") => {
                let app_id = to_js_string(get(Some(st), "app_id"));
                if !(1..=10).contains(&app_id.len()) || !app_id.bytes().all(|b| b.is_ascii_digit())
                {
                    ck.bad
                        .push(format!("{at}.app_id must be a Steam app number"));
                }
                if !matches!(str_of(get(Some(st), "layout")), Some(l) if WORKSHOP_LAYOUTS.contains(&l))
                {
                    ck.bad
                        .push(format!("{at}.layout must be one of vpk, folder"));
                }
                let ids = get(Some(st), "ids");
                let ids_field = fields.iter().find(|&f| strict_eq(get(Some(f), "key"), ids));
                let is_ids = ids_field.is_some_and(|f| str_of(get(Some(f), "type")) == Some("ids"));
                if !is_ids {
                    ck.bad
                        .push(format!("{at}.ids must name a field of type ids"));
                }
                let expect = get(Some(st), "expect");
                let expect_ok = is_array(expect)
                    && arr(expect).iter().all(|x| {
                        str_of(Some(x)).is_some_and(|s| !s.is_empty() && !s.contains('/'))
                    });
                if expect.is_some() && !expect_ok {
                    ck.bad.push(format!(
                        "{at}.expect must be a list of file or folder names (a leading * allowed)"
                    ));
                }
                let note = get(Some(st), "note");
                if note.is_some() && !is_str(note) {
                    ck.bad.push(format!("{at}.note must be text"));
                }
            }
            Some("line_set") => {
                let set = get(Some(st), "set");
                if !is_obj(set) {
                    ck.bad
                        .push(format!("{at}.set must be a table of Key = \"value\""));
                } else {
                    for (k, v) in entries_of(set) {
                        if !ident(k, true) {
                            ck.bad.push(format!("{at}.set.{k} is not a plain key name"));
                        }
                        ck.template(&format!("{at}.set.{k}"), Some(v), &[]);
                    }
                }
                let create = get(Some(st), "create");
                if create.is_some() {
                    let ok = is_array(create) && arr(create).iter().all(|x| is_str(Some(x)));
                    if !ok {
                        ck.bad.push(format!("{at}.create must be a list of lines"));
                    } else {
                        for (j, x) in arr(create).iter().enumerate() {
                            ck.template(&format!("{at}.create[{j}]"), Some(x), &[]);
                        }
                    }
                }
            }
            Some("ini_set") => {
                let set = get(Some(st), "set");
                if !is_obj(set) {
                    ck.bad
                        .push(format!("{at}.set must be a table of Key = \"value\""));
                } else {
                    for (k, v) in entries_of(set) {
                        ck.template(&format!("{at}.set.{k}"), Some(v), &[]);
                    }
                }
                let create = get(Some(st), "create");
                if create.is_some() && !matches!(create, Some(Value::Bool(_))) {
                    ck.bad.push(format!("{at}.create must be true or false"));
                }
            }
            _ => {}
        }
    }

    ck.bad
}

/// The game id pattern: `^[a-z0-9][a-z0-9-]*$`.
fn valid_game_id(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `^[A-Za-z][A-Za-z0-9_]*$` (or with `.` allowed when `allow_dot`).
fn ident(s: &str, allow_dot: bool) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || (allow_dot && c == '.'))
}

/// `KEY_RE.test(key ?? "")`.
fn key_ok(v: Option<&Value>) -> bool {
    ident(&or_empty(v), false)
}

/// `value` is a number that is an integer from `lo` to `hi`.
fn in_range(v: Option<&Value>, lo: f64, hi: f64) -> bool {
    as_integer(v).is_some_and(|n| (lo..=hi).contains(&n))
}

/// Replace every `{...}` (no braces inside) with `with`, as `text.replace(/\{[^{}]*\}/g, with)` does.
fn replace_groups(s: &str, with: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut last = 0;
    for (start, end, _) in simple_groups(&cs) {
        out.extend(cs[last..start].iter());
        out.push_str(with);
        last = end;
    }
    out.extend(cs[last..].iter());
    out
}

/// Remove every `{{` and `}}` pair, left to right.
fn strip_double(s: &str) -> Vec<char> {
    let cs: Vec<char> = s.chars().collect();
    let mut out = Vec::with_capacity(cs.len());
    let mut i = 0;
    while i < cs.len() {
        let pair = i + 1 < cs.len()
            && ((cs[i] == '{' && cs[i + 1] == '{') || (cs[i] == '}' && cs[i + 1] == '}'));
        if pair {
            i += 2;
        } else {
            out.push(cs[i]);
            i += 1;
        }
    }
    out
}

/// The matches of `\{([^{}]*)\}`: (start, end exclusive, inner text).
fn simple_groups(cs: &[char]) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '{' {
            let mut j = i + 1;
            while j < cs.len() && cs[j] != '{' && cs[j] != '}' {
                j += 1;
            }
            if j < cs.len() && cs[j] == '}' {
                out.push((i, j + 1, cs[i + 1..j].iter().collect()));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// `placeholdersOf`: each `{name|filter|...}` in a template, as (name, filters).
fn placeholders_of(text: &str) -> Vec<(String, Vec<String>)> {
    let cs = strip_double(text);
    simple_groups(&cs)
        .into_iter()
        .map(|(_, _, inner)| {
            let mut parts = inner.split('|');
            let name = parts.next().unwrap_or_default().to_string();
            (name, parts.map(str::to_string).collect())
        })
        .collect()
}

/// Does a template have a `{` left over once literal braces and placeholders are taken out?
fn has_unclosed_brace(text: &str) -> bool {
    let cs = strip_double(text);
    let mut covered = vec![false; cs.len()];
    for (start, end, _) in simple_groups(&cs) {
        for flag in &mut covered[start..end] {
            *flag = true;
        }
    }
    cs.iter().enumerate().any(|(i, c)| *c == '{' && !covered[i])
}

/// `relPathProblem` for a string: why a path is not a safe install-relative path, or `None`.
pub(crate) fn rel_problem_str(p: &str) -> Option<&'static str> {
    if p.is_empty() {
        return None;
    }
    let b = p.as_bytes();
    if matches!(b[0], b'/' | b'\\') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
    {
        return Some("must be relative to the install folder");
    }
    if p.contains('\\') {
        return Some("must use forward slashes");
    }
    if p.split('/').any(|seg| seg == "..") {
        return Some("must not contain ..");
    }
    None
}

/// `relPathProblem` for a value: a non-string is "must be a string".
fn rel_problem(v: Option<&Value>) -> Option<&'static str> {
    match str_of(v) {
        Some(s) => rel_problem_str(s),
        None => Some("must be a string"),
    }
}

/// `relPathProblem(v ?? "")`: a missing value is the install root, which is fine.
fn rel_problem_or_empty(v: Option<&Value>) -> Option<&'static str> {
    match v {
        None | Some(Value::Null) => None,
        other => rel_problem(other),
    }
}

/// Mutable state while validating: the keys in scope and the problems so far.
#[derive(Default)]
struct Checks {
    known: HashSet<String>,
    bad: Vec<String>,
}

impl Checks {
    /// `known.has(v)`: only a string can be a known key.
    fn known_has(&self, v: Option<&Value>) -> bool {
        str_of(v).is_some_and(|s| self.known.contains(s))
    }

    /// Add a key to the known set, reporting a duplicate or reserved one.
    fn reserve(&mut self, key: &str) {
        if self.known.contains(key) {
            self.bad.push(format!("duplicate or reserved key {key}"));
        }
        self.known.insert(key.to_string());
    }

    /// One `[[field]]` (its key is already known to be a valid key).
    fn field(&mut self, f: &Value, key: &str) {
        let ftype = str_of(get(Some(f), "type"));
        if self.known.contains(key) {
            self.bad.push(format!("duplicate or reserved key {key}"));
        }
        self.known.insert(key.to_string());
        if !ftype.is_some_and(|t| FIELD_TYPES.contains(&t)) {
            self.bad.push(format!(
                "field {key}: type must be one of {}",
                FIELD_TYPES.join(", ")
            ));
        }
        if ftype == Some("int") {
            for k in ["min", "max", "default"] {
                let v = get(Some(f), k);
                if v.is_some() && as_integer(v).is_none() {
                    self.bad
                        .push(format!("field {key}: {k} must be an integer"));
                }
            }
            if let (Some(min), Some(max)) = (get(Some(f), "min"), get(Some(f), "max")) {
                if js_greater(min, max) {
                    self.bad.push(format!("field {key}: min is above max"));
                }
            }
            let overflow = get(Some(f), "overflow");
            if overflow.is_some() && !matches!(str_of(overflow), Some("clamp" | "default")) {
                self.bad
                    .push(format!("field {key}: overflow must be clamp or default"));
            }
        }
        if ftype == Some("enum") {
            let values = get(Some(f), "values");
            let ok = is_array(values)
                && !arr(values).is_empty()
                && arr(values).iter().all(|v| is_str(Some(v)));
            if !ok {
                self.bad.push(format!("field {key}: enum needs values"));
            }
        }
        let clean_default = get(Some(f), "clean_default");
        if clean_default.is_some() && !matches!(clean_default, Some(Value::Bool(_))) {
            self.bad
                .push(format!("field {key}: clean_default must be true or false"));
        }
        let default_from = get(Some(f), "default_from");
        if default_from.is_some() && !is_str(default_from) {
            self.bad
                .push(format!("field {key}: default_from must be a key"));
        }
        let choices = get(Some(f), "choices");
        if choices.is_some() && !(is_array(choices) && arr(choices).iter().all(|c| is_str(Some(c))))
        {
            self.bad
                .push(format!("field {key}: choices must be a list of strings"));
        }
        let required = get(Some(f), "required");
        if required.is_some() && !matches!(required, Some(Value::Bool(_))) {
            self.bad
                .push(format!("field {key}: required must be true or false"));
        }
        let max_len = get(Some(f), "max_len");
        if max_len.is_some() && !as_integer(max_len).is_some_and(|n| n > 0.0) {
            self.bad
                .push(format!("field {key}: max_len must be a positive integer"));
        }
        let strip = get(Some(f), "strip");
        if strip.is_some() && JsRegex::new(&to_js_string(strip), false).is_err() {
            self.bad.push(format!(
                "field {key}: strip is not a valid regular expression"
            ));
        }
        let pattern = get(Some(f), "pattern");
        if pattern.is_some() && JsRegex::new(&to_js_string(pattern), false).is_err() {
            self.bad.push(format!(
                "field {key}: pattern is not a valid regular expression"
            ));
        }
        if get(Some(f), "replace").is_some() {
            for r in as_list(get(Some(f), "replace")) {
                let source = match get(Some(r), "pattern") {
                    None => String::new(),
                    Some(p) => to_js_string(Some(p)),
                };
                if JsRegex::new(&source, false).is_err() {
                    self.bad.push(format!(
                        "field {key}: replace needs {{ pattern, with }} with a valid regular expression"
                    ));
                }
                if !is_str(get(Some(r), "with")) {
                    self.bad
                        .push(format!("field {key}: replace.with must be a string"));
                }
            }
        }
        let generate = get(Some(f), "generate");
        if generate.is_some() && !in_range(generate, 1.0, 128.0) {
            self.bad.push(format!(
                "field {key}: generate must be a length from 1 to 128"
            ));
        }
        let max_items = get(Some(f), "max_items");
        if max_items.is_some() && !as_integer(max_items).is_some_and(|n| n > 0.0) {
            self.bad
                .push(format!("field {key}: max_items must be a positive integer"));
        }
    }

    /// `[entry]`: how the saved server entry is built from the settings.
    fn entry(&mut self, en: &Value) {
        if !is_obj(Some(en)) {
            self.bad.push("[entry] must be a table".to_string());
            return;
        }
        for (k, _) in entries_of(Some(en)) {
            if !ENTRY_KEYS.contains(&k) {
                self.bad.push(format!("entry.{k} is not a known key"));
            }
        }
        let start = get(Some(en), "start_script");
        let start_ok = str_of(start).is_some_and(|s| {
            !s.is_empty()
                && s.chars().all(|c| {
                    !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                        && (c as u32) > 0x1f
                })
        });
        if !start_ok {
            self.bad
                .push("entry.start_script must be a file name".to_string());
        }
        for k in ["config_path", "working_dir"] {
            let v = get(Some(en), k);
            if v.is_some() {
                self.entry_path(&format!("entry.{k}"), v);
            }
        }
        let session = get(Some(en), "session_name");
        if session.is_some() {
            self.template("entry.session_name", session, &[]);
        }
        for k in ["query_port", "server_password"] {
            let v = get(Some(en), k);
            if v.is_some() && !matches!(v, Some(Value::Bool(_))) {
                self.bad.push(format!("entry.{k} must be true or false"));
            }
        }
        let config_paths = get(Some(en), "config_paths");
        if config_paths.is_some() {
            if !is_obj(config_paths) {
                self.bad
                    .push("entry.config_paths must be a table".to_string());
            } else {
                for (k, v) in entries_of(config_paths) {
                    self.entry_path(&format!("entry.config_paths.{k}"), Some(v));
                }
            }
        }
        let extra = get(Some(en), "extra");
        if extra.is_some() {
            if !is_obj(extra) {
                self.bad.push("entry.extra must be a table".to_string());
            } else {
                for (k, v) in entries_of(extra) {
                    if !ident(k, false) {
                        self.bad
                            .push(format!("entry.extra key {k} is not a plain name"));
                    } else if ENTRY_RESERVED.contains(&k) {
                        self.bad
                            .push(format!("entry.extra.{k} is set by the panel"));
                    }
                    self.template(&format!("entry.extra.{k}"), Some(v), &[]);
                }
            }
        }
    }

    /// A path template in `[entry]`: a template, and a safe relative path once the placeholders are filled with `x`.
    fn entry_path(&mut self, at: &str, text: Option<&Value>) {
        self.template(at, text, &[]);
        if let Some(s) = str_of(text) {
            if let Some(pp) = rel_problem_str(&replace_groups(s, "x")) {
                self.bad.push(format!("{at} {pp}"));
            }
        }
    }

    /// `checkTemplate`: a string whose `{name|filter}` placeholders are known values and filters.
    fn template(&mut self, at: &str, text: Option<&Value>, extra: &[&str]) {
        let Some(text) = str_of(text) else {
            self.bad.push(format!("{at} must be a string"));
            return;
        };
        if has_unclosed_brace(text) {
            self.bad.push(format!(
                "{at} has an unclosed {{; write {{{{ for a literal one"
            ));
        }
        for (name, filters) in placeholders_of(text) {
            if !self.known.contains(&name) && !extra.contains(&name.as_str()) {
                self.bad.push(format!("{at} uses unknown value {{{name}}}"));
            }
            for f in filters {
                if !FILTERS.contains(&f.as_str()) {
                    self.bad.push(format!("{at} uses unknown filter |{f}"));
                }
            }
        }
    }

    /// `checkCond`: a `when` / `unless` condition naming known keys.
    fn cond(&mut self, at: &str, c: Option<&Value>, required: bool) {
        let when = as_list(get(c, "when"));
        let unless = as_list(get(c, "unless"));
        if required && when.is_empty() && unless.is_empty() {
            self.bad.push(format!("{at} needs when or unless"));
        }
        for k in when.into_iter().chain(unless) {
            let known = str_of(Some(k)).is_some_and(|s| self.known.contains(s));
            if !known {
                self.bad.push(format!(
                    "{at}: condition names unknown key {}",
                    to_js_string(Some(k))
                ));
            }
        }
    }
}

/// `[install.web]` problems.
fn web_problems(w: &Value) -> Vec<String> {
    let mut bad = Vec::new();
    if !is_obj(Some(w)) {
        return vec!["install.web must be a table".to_string()];
    }
    if !matches!(str_of(get(Some(w), "resolver")), Some(r) if WEB_RESOLVERS.contains(&r)) {
        bad.push(format!(
            "install.web.resolver must be one of {}",
            WEB_RESOLVERS.join(", ")
        ));
    }
    for k in ["version", "label"] {
        if !is_nonempty_str(get(Some(w), k)) {
            bad.push(format!("install.web.{k} is required"));
        }
    }
    let kind = str_of(get(Some(w), "kind"));
    if !matches!(kind, Some(k) if WEB_KINDS.contains(&k)) {
        bad.push(format!(
            "install.web.kind must be one of {}",
            WEB_KINDS.join(", ")
        ));
    }
    if kind == Some("file") {
        let file_name = get(Some(w), "file_name");
        let pp = rel_problem(file_name);
        if pp.is_some() || !truthy(file_name) {
            bad.push(format!(
                "install.web.file_name {}",
                pp.unwrap_or("is required")
            ));
        }
    }
    let expect = get(Some(w), "expect");
    if expect.is_some() {
        if !is_array(expect) {
            bad.push("install.web.expect must be a list of paths".to_string());
        } else {
            for e in arr(expect) {
                if rel_problem(Some(e)).is_some() || !truthy(Some(e)) {
                    bad.push("install.web.expect has a bad path".to_string());
                }
            }
        }
    }
    let extra = get(Some(w), "extra");
    if extra.is_some() && !is_array(extra) {
        bad.push("install.web.extra must be an array of tables".to_string());
    }
    for (i, x) in arr(extra).iter().enumerate() {
        let xw = format!("install.web.extra[{i}]");
        if !is_obj(Some(x)) {
            bad.push(format!("{xw} must be a table"));
            continue;
        }
        for k in ["label", "why", "url", "sha256", "signer", "pick"] {
            if !is_nonempty_str(get(Some(x), k)) {
                bad.push(format!("{xw}.{k} is required"));
            }
        }
        if !matches!(str_of(get(Some(x), "kind")), Some(k) if EXTRA_KINDS.contains(&k)) {
            bad.push(format!(
                "{xw}.kind must be one of {}",
                EXTRA_KINDS.join(", ")
            ));
        }
        let hosts = get(Some(x), "hosts");
        let hosts_ok = is_array(hosts)
            && !arr(hosts).is_empty()
            && arr(hosts).iter().all(|h| is_nonempty_str(Some(h)));
        if !hosts_ok {
            bad.push(format!("{xw}.hosts must be a list of host names"));
        }
        if !as_integer(get(Some(x), "bytes")).is_some_and(|n| n > 0.0) {
            bad.push(format!("{xw}.bytes must be a positive integer"));
        }
        if let Some(sha) = str_of(get(Some(x), "sha256")) {
            let hex = sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            if !hex {
                bad.push(format!("{xw}.sha256 must be 64 lowercase hex digits"));
            }
        }
        if let Some(pick) = str_of(get(Some(x), "pick")) {
            if JsRegex::new(pick, true).is_err() {
                bad.push(format!("{xw}.pick is not a valid regular expression"));
            }
        }
        let expect_x = get(Some(x), "expect");
        if !is_array(expect_x) || arr(expect_x).iter().any(|e| !is_nonempty_str(Some(e))) {
            bad.push(format!("{xw}.expect must be a list of file names"));
        }
        if let Some(p) = rel_problem_or_empty(get(Some(x), "into")) {
            bad.push(format!("{xw}.into {p}"));
        }
    }
    bad
}

/// `[ui]` problems.
fn ui_problems(ui: &Value) -> Vec<String> {
    let mut bad = Vec::new();
    if !is_obj(Some(ui)) {
        return vec!["[ui] must be a table".to_string()];
    }
    let fields = get(Some(ui), "fields");
    if !(is_array(fields)
        && arr(fields)
            .iter()
            .all(|k| str_of(Some(k)).is_some_and(|s| ident(s, false))))
    {
        bad.push("ui.fields must be a list of field keys".to_string());
    }
    let address = get(Some(ui), "session_is_address");
    if address.is_some() && !matches!(address, Some(Value::Bool(_))) {
        bad.push("ui.session_is_address must be true or false".to_string());
    }
    let meta = get(Some(ui), "field_meta");
    if meta.is_some() {
        if !is_obj(meta) {
            bad.push("ui.field_meta must be a table".to_string());
        } else {
            for (k, m) in entries_of(meta) {
                if !is_obj(Some(m))
                    || !is_str(get(Some(m), "label"))
                    || !is_str(get(Some(m), "type"))
                {
                    bad.push(format!("ui.field_meta.{k} needs a label and a type"));
                }
            }
        }
    }
    let choices = get(Some(ui), "map_choices");
    if choices.is_some() {
        let ok = is_array(choices)
            && arr(choices).iter().all(|c| {
                is_obj(Some(c)) && is_str(get(Some(c), "code")) && is_str(get(Some(c), "label"))
            });
        if !ok {
            bad.push("ui.map_choices must be a list of { code, label }".to_string());
        }
    }
    bad
}

/// The problems with a `[mods]` block, as sentences (`validateModBlock` without a source list).
pub(crate) fn mod_block_problems(block: &Value) -> Vec<String> {
    if !matches!(block, Value::Object(_)) {
        return vec!["the mods block must be an object".to_string()];
    }
    let mut problems = Vec::new();
    for (key, _) in entries_of(Some(block)) {
        if !MOD_KEYS.contains(&key) {
            problems.push(format!("unknown key {key}"));
        }
    }
    let adapter = str_of(get(Some(block), "adapter"));
    if !matches!(adapter, Some(a) if MOD_ADAPTERS.contains(&a)) {
        problems.push(format!(
            "adapter must be one of {}",
            MOD_ADAPTERS.join(", ")
        ));
    }
    if !str_of(get(Some(block), "label")).is_some_and(|s| !trim(s).is_empty()) {
        problems.push("label must be a non-empty string".to_string());
    }
    if matches!(adapter, Some(a) if DIR_ADAPTERS.contains(&a)) {
        problems.extend(mod_dir_problems(get(Some(block), "dir")));
    } else if adapter == Some("script-ids") {
        if get(Some(block), "dir").is_some() {
            problems.push("script-ids takes no dir".to_string());
        }
        if !is_nonempty_str(get(Some(block), "flag")) {
            problems.push("script-ids needs a flag".to_string());
        }
    }
    let accepts = get(Some(block), "accepts");
    if accepts.is_some() {
        if !is_array(accepts) {
            problems.push("accepts must be an array".to_string());
        } else {
            for item in arr(accepts) {
                let ok = match str_of(Some(item)) {
                    Some("archive") => true,
                    Some(s) => accept_ext(s),
                    None => false,
                };
                if !ok {
                    problems.push(format!(
                        "accepts item {} must be \"archive\" or a file extension like \".jar\"",
                        json_text(item)
                    ));
                }
            }
        }
    }
    let sources = get(Some(block), "sources");
    if sources.is_some() {
        if !is_array(sources) {
            problems.push("sources must be an array".to_string());
        } else {
            for item in arr(sources) {
                if !is_str(Some(item)) {
                    problems.push("sources must hold strings".to_string());
                }
            }
            if distinct_count(arr(sources)) != arr(sources).len() {
                problems.push("sources must not repeat".to_string());
            }
        }
    }
    let loader = get(Some(block), "loader");
    if loader.is_some() && !matches!(str_of(loader), Some(l) if MOD_LOADERS.contains(&l)) {
        problems.push(format!("loader must be one of {}", MOD_LOADERS.join(", ")));
    }
    let gvf = get(Some(block), "gameVersionFrom");
    if gvf.is_some() && !str_of(gvf).is_some_and(dotted_path) {
        problems.push(
            "gameVersionFrom must be a field path like mcVersion or versions.game".to_string(),
        );
    }
    let note = get(Some(block), "note");
    if note.is_some() && !is_str(note) {
        problems.push("note must be a string".to_string());
    }
    for k in ["appId", "community", "flag"] {
        let v = get(Some(block), k);
        if v.is_some() && !is_nonempty_str(v) {
            problems.push(format!("{k} must be a non-empty string"));
        }
    }
    let framework = get(Some(block), "framework");
    if framework.is_some()
        && !(is_obj(framework) && is_str(get(framework, "owner")) && is_str(get(framework, "name")))
    {
        problems.push("framework must be { owner, name }".to_string());
    }
    problems
}

/// `ACCEPT_EXT`: `^\.[a-z0-9]{1,10}$`.
fn accept_ext(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('.') else {
        return false;
    };
    (1..=10).contains(&rest.len())
        && rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// `DOTTED_PATH`: `name` or `name.name...`, each part a letter then letters and digits.
fn dotted_path(s: &str) -> bool {
    s.split('.').all(|part| {
        let mut chars = part.chars();
        matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric())
    })
}

/// `dirProblems`: a `{ base, rel }` table that stays inside the folder it names.
fn mod_dir_problems(dir: Option<&Value>) -> Vec<String> {
    if !is_obj(dir) {
        return vec!["dir is required: { base, rel }".to_string()];
    }
    let mut problems = Vec::new();
    if !matches!(str_of(get(dir, "base")), Some("working" | "install")) {
        problems.push("dir.base must be \"working\" or \"install\"".to_string());
    }
    match str_of(get(dir, "rel")) {
        None | Some("") => problems.push("dir.rel must be a non-empty string".to_string()),
        Some(rel) if rel.contains('\0') => problems.push("dir.rel has a NUL character".to_string()),
        Some(rel) if win_absolute(rel) => {
            problems.push("dir.rel must be relative, not absolute".to_string())
        }
        Some(rel) if rel.split(['\\', '/']).any(|seg| seg == "..") => {
            problems.push("dir.rel must not go up with ..".to_string());
        }
        Some(_) => {}
    }
    problems
}

/// Node's `path.win32.isAbsolute` plus a drive letter: a leading slash or backslash, or `X:`.
fn win_absolute(rel: &str) -> bool {
    let b = rel.as_bytes();
    matches!(b.first(), Some(b'/' | b'\\'))
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// How many distinct values an array holds (JS `new Set(array).size`).
fn distinct_count(items: &[Value]) -> usize {
    let mut seen: Vec<&Value> = Vec::new();
    for item in items {
        if !seen.iter().any(|s| same_value_zero(s, item)) {
            seen.push(item);
        }
    }
    seen.len()
}

fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Null, Value::Null) => true,
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => false,
    }
}

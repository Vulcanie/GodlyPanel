//! Rendering a pack for one server: the resolved settings, the launch (exe, cwd, argv, env), the config files, the
//! warnings, the saved entry fields, the save-before-stop console and the install steps. The results and the error
//! messages are those of packs.js and packRuntime.js (`quoteArg`).

use std::fmt;

use serde_json::{Map, Value};

use crate::js::{
    arr, as_list, collapse_spaces, entries_of, get, json_string, or_empty, str_of, strip_controls,
    to_js_string, to_number, trim, truthy, utf16_len, utf16_prefix, Params, Val, Values,
};
use crate::pattern::JsRegex;
use crate::validate::BUILTINS;

/// A render that the pack's own rules refuse, with the message the Node code gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderError {
    message: String,
}

impl RenderError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The message, as the Node code words it.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RenderError {}

/// Where generated secrets get their random bytes. The default is the operating system; tests pass fixed bytes.
pub trait RandomSource {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), RenderError>;
}

/// The operating system's random bytes (`crypto.randomBytes` in the Node code).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsRandom;

impl RandomSource for OsRandom {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), RenderError> {
        getrandom::fill(buf).map_err(|e| RenderError::new(format!("random source failed: {e}")))
    }
}

/// The launch for one OS: `{ exe, cwd, args, env }`, cwd relative to the install folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackLaunch {
    pub exe: String,
    pub cwd: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl PackLaunch {
    /// The Windows command line: the argv quoted by [`quote_argv`].
    pub fn command_line(&self) -> String {
        quote_argv(&self.args)
    }

    /// `{ exe, cwd, args, env }` as JSON, in that key order.
    pub fn to_json(&self) -> Value {
        let mut env = Map::new();
        for (k, v) in &self.env {
            env.insert(k.clone(), Value::String(v.clone()));
        }
        let mut out = Map::new();
        out.insert("exe".into(), Value::String(self.exe.clone()));
        out.insert("cwd".into(), Value::String(self.cwd.clone()));
        out.insert(
            "args".into(),
            Value::Array(self.args.iter().cloned().map(Value::String).collect()),
        );
        out.insert("env".into(), Value::Object(env));
        Value::Object(out)
    }
}

/// A config file to write when a server is created: `path` relative to the install folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackConfigFile {
    pub path: String,
    pub content: String,
}

/// The fields of the saved server entry that a pack decides (`buildEntryFields`).
#[derive(Debug, Clone, PartialEq)]
pub struct EntryFields {
    pub start_script: Option<String>,
    pub config_path: Option<String>,
    pub config_paths: Option<Vec<(String, String)>>,
    /// Only set when the pack has `session_name`.
    pub session_name: Option<String>,
    pub query_port: bool,
    pub server_password: bool,
    pub working_dir: String,
    pub extra: Vec<(String, Val)>,
}

impl EntryFields {
    /// The entry fields as JSON, in the Node object's key order (`undefined` keys are left out).
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        if let Some(s) = &self.start_script {
            out.insert("startScript".into(), Value::String(s.clone()));
        }
        out.insert(
            "configPath".into(),
            self.config_path.clone().map_or(Value::Null, Value::String),
        );
        let paths = self.config_paths.as_ref().map_or(Value::Null, |pairs| {
            let mut m = Map::new();
            for (k, v) in pairs {
                m.insert(k.clone(), Value::String(v.clone()));
            }
            Value::Object(m)
        });
        out.insert("configPaths".into(), paths);
        if let Some(s) = &self.session_name {
            out.insert("sessionName".into(), Value::String(s.clone()));
        }
        out.insert("queryPort".into(), Value::Bool(self.query_port));
        out.insert("serverPassword".into(), Value::Bool(self.server_password));
        out.insert("workingDir".into(), Value::String(self.working_dir.clone()));
        let mut extra = Map::new();
        for (k, v) in &self.extra {
            extra.insert(k.clone(), v.to_json());
        }
        out.insert("extra".into(), Value::Object(extra));
        Value::Object(out)
    }
}

/// The save-before-stop console: the telnet port and the command to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackStop {
    pub telnet_port: u16,
    pub telnet_save_command: String,
}

impl PackStop {
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("telnetPort".into(), Value::from(self.telnet_port));
        out.insert(
            "telnetSaveCommand".into(),
            Value::String(self.telnet_save_command.clone()),
        );
        Value::Object(out)
    }
}

/// One install-time step with its templates filled. Fields a pack passes through unchanged stay JSON values.
#[derive(Debug, Clone, PartialEq)]
pub enum PackInstallStep {
    CopyIfMissing {
        from: String,
        to: String,
        guard: Option<String>,
    },
    IniSet {
        path: String,
        section: Value,
        set: Vec<(String, String)>,
        create: bool,
    },
    LineSet {
        path: String,
        set: Vec<(String, String)>,
        create: Option<Vec<String>>,
    },
    WebInstall {
        resolver: Value,
        file_name: Value,
    },
    WorkshopDownload {
        app_id: String,
        ids: String,
        to: String,
        layout: Value,
        expect: Value,
        note: Value,
    },
}

impl PackInstallStep {
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        match self {
            PackInstallStep::CopyIfMissing { from, to, guard } => {
                out.insert("type".into(), Value::from("copy_if_missing"));
                out.insert("from".into(), Value::String(from.clone()));
                out.insert("to".into(), Value::String(to.clone()));
                if let Some(g) = guard {
                    out.insert("guard".into(), Value::String(g.clone()));
                }
            }
            PackInstallStep::IniSet {
                path,
                section,
                set,
                create,
            } => {
                out.insert("type".into(), Value::from("ini_set"));
                out.insert("path".into(), Value::String(path.clone()));
                out.insert("section".into(), section.clone());
                out.insert("set".into(), pairs_json(set));
                if *create {
                    out.insert("create".into(), Value::Bool(true));
                }
            }
            PackInstallStep::LineSet { path, set, create } => {
                out.insert("type".into(), Value::from("line_set"));
                out.insert("path".into(), Value::String(path.clone()));
                out.insert("set".into(), pairs_json(set));
                if let Some(lines) = create {
                    out.insert(
                        "create".into(),
                        Value::Array(lines.iter().cloned().map(Value::String).collect()),
                    );
                }
            }
            PackInstallStep::WebInstall {
                resolver,
                file_name,
            } => {
                out.insert("type".into(), Value::from("web_install"));
                out.insert("resolver".into(), resolver.clone());
                out.insert("file_name".into(), file_name.clone());
            }
            PackInstallStep::WorkshopDownload {
                app_id,
                ids,
                to,
                layout,
                expect,
                note,
            } => {
                out.insert("type".into(), Value::from("workshop_download"));
                out.insert("app_id".into(), Value::String(app_id.clone()));
                out.insert("ids".into(), Value::String(ids.clone()));
                out.insert("to".into(), Value::String(to.clone()));
                out.insert("layout".into(), layout.clone());
                out.insert("expect".into(), expect.clone());
                out.insert("note".into(), note.clone());
            }
        }
        Value::Object(out)
    }
}

fn pairs_json(pairs: &[(String, String)]) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(m)
}

/// The resolved settings of a server (`resolveValues`): the panel's own values, then the declared fields, ports,
/// derived numbers and composed text, in that order.
pub fn resolve_values(pack: &Value, raw: &Params) -> Result<Values, RenderError> {
    resolve_values_with(pack, raw, &mut OsRandom)
}

/// [`resolve_values`] with the random source for generated fields given.
pub fn resolve_values_with(
    pack: &Value,
    raw: &Params,
    rng: &mut dyn RandomSource,
) -> Result<Values, RenderError> {
    let mut values = Values::default();
    for key in BUILTINS {
        if let Some(v) = raw.get(key) {
            values.set(key, Val::Str(strip_controls(&v.to_js_string())));
        }
    }
    for p in arr(get(Some(pack), "port")) {
        let key = to_js_string(get(Some(p), "key"));
        let n = raw.get(&key).map_or(f64::NAN, Val::to_number);
        let v = if n.is_finite() {
            n
        } else {
            to_number(get(Some(p), "default"))
        };
        let min = get(Some(p), "min");
        let max = get(Some(p), "max");
        if (min.is_some() && v < to_number(min)) || (max.is_some() && v > to_number(max)) {
            let lo = min.map_or_else(|| "1".to_string(), |m| to_js_string(Some(m)));
            let hi = max.map_or_else(|| "65535".to_string(), |m| to_js_string(Some(m)));
            return Err(RenderError::new(format!(
                "The game port must be a number from {lo} to {hi}."
            )));
        }
        values.set(&key, Val::Num(v));
    }
    for f in arr(get(Some(pack), "field")) {
        let key = to_js_string(get(Some(f), "key"));
        if let Some(v) = resolve_field(f, &key, raw, &values, rng)? {
            values.set(&key, v);
        }
    }
    for d in arr(get(Some(pack), "derive")) {
        let key = to_js_string(get(Some(d), "key"));
        let from = to_js_string(get(Some(d), "from"));
        let base = values.get(&from).map_or(f64::NAN, Val::to_number);
        let add = to_number(get(Some(d), "add"));
        values.set(&key, Val::Num(base + add));
    }
    for c in arr(get(Some(pack), "compose")) {
        let key = to_js_string(get(Some(c), "key"));
        let text = if cond_ok(Some(c), &values) {
            fill_value(get(Some(c), "text"), &values, None)?
        } else {
            String::new()
        };
        values.set(&key, Val::Str(text));
    }
    Ok(values)
}

/// One declared field's resolved value; `None` is JS `undefined` (an `int` with no default and no valid number).
fn resolve_field(
    f: &Value,
    key: &str,
    raw: &Params,
    values: &Values,
    rng: &mut dyn RandomSource,
) -> Result<Option<Val>, RenderError> {
    let label = label_of(f, key);
    match str_of(get(Some(f), "type")) {
        Some("int") => {
            let n = raw.get(key).map_or(f64::NAN, Val::to_number).floor();
            let fallback = get(Some(f), "default").map(|d| Val::Num(to_number(Some(d))));
            let min = get(Some(f), "min").map(|m| to_number(Some(m)));
            let max = get(Some(f), "max").map(|m| to_number(Some(m)));
            if !n.is_finite() || min.is_some_and(|m| n < m) {
                return Ok(fallback);
            }
            if let Some(m) = max {
                if n > m {
                    let overflow_default = str_of(get(Some(f), "overflow")) == Some("default");
                    return Ok(if overflow_default {
                        fallback
                    } else {
                        Some(Val::Num(m))
                    });
                }
            }
            Ok(Some(Val::Num(n)))
        }
        Some("bool") => {
            let on = match raw.get(key) {
                Some(Val::Bool(b)) => *b,
                Some(Val::Str(s)) => s == "true" || s == "1",
                Some(Val::Num(n)) => *n == 1.0,
                None => false,
            };
            Ok(Some(Val::Bool(on)))
        }
        Some("enum") => {
            let s = raw
                .get(key)
                .map_or_else(|| "undefined".to_string(), Val::to_js_string);
            let allowed = arr(get(Some(f), "values"))
                .iter()
                .any(|x| str_of(Some(x)) == Some(s.as_str()));
            if allowed {
                return Ok(Some(Val::Str(s)));
            }
            let fallback = match get(Some(f), "default") {
                None | Some(Value::Null) => arr(get(Some(f), "values"))
                    .first()
                    .map(|v| Val::Str(or_empty(Some(v)))),
                Some(d) => Some(Val::from_json(d).unwrap_or_else(|| Val::Str(or_empty(Some(d))))),
            };
            Ok(fallback)
        }
        Some("ids") => {
            let text = raw.get(key).map(Val::to_js_string).unwrap_or_default();
            let mut items: Vec<String> = Vec::new();
            for part in split_ids(&text) {
                let id = if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
                    part.to_string()
                } else {
                    match workshop_id_in_link(part) {
                        Some(id) => id,
                        None => {
                            return Err(RenderError::new(format!(
                                "{label}: \"{}\" is not a Workshop id or link.",
                                utf16_prefix(part, 40)
                            )))
                        }
                    }
                };
                if !items.contains(&id) {
                    items.push(id);
                }
            }
            if let Some(max) = get(Some(f), "max_items").filter(|v| truthy(Some(v))) {
                let max = to_number(Some(max));
                if items.len() as f64 > max {
                    return Err(RenderError::new(format!(
                        "{label} can hold at most {} ids.",
                        number_text(max)
                    )));
                }
            }
            if items.is_empty() && truthy(get(Some(f), "required")) {
                return Err(RenderError::new(format!("{label} is required.")));
            }
            Ok(Some(Val::Str(items.join(","))))
        }
        _ => resolve_text(f, key, &label, raw, values, rng).map(|s| Some(Val::Str(s))),
    }
}

/// A text or password field: trimmed, cleaned, checked, and filled from its defaults.
fn resolve_text(
    f: &Value,
    key: &str,
    label: &str,
    raw: &Params,
    values: &Values,
    rng: &mut dyn RandomSource,
) -> Result<String, RenderError> {
    let mut trimmed = raw
        .get(key)
        .map_or_else(String::new, |v| trim(&v.to_js_string()).to_string());
    let strip = get(Some(f), "strip");
    if truthy(strip) {
        let re = compile(&to_js_string(strip))?;
        trimmed = trim(&collapse_spaces(&replace_with(&re, &trimmed, "")?)).to_string();
    }
    for r in as_list(get(Some(f), "replace")) {
        let re = compile(&pattern_source(get(Some(r), "pattern")))?;
        trimmed = replace_with(&re, &trimmed, &to_js_string(get(Some(r), "with")))?;
    }
    if let Some(pattern) = get(Some(f), "pattern").filter(|p| truthy(Some(p))) {
        if !trimmed.is_empty()
            && !compile(&to_js_string(Some(pattern)))?
                .is_match(&trimmed)
                .map_err(RenderError::new)?
        {
            return Err(RenderError::new(format!(
                "{label} has a character or form this game's config cannot hold."
            )));
        }
    }
    let max_len = get(Some(f), "max_len")
        .filter(|v| truthy(Some(v)))
        .map(|v| to_number(Some(v)));
    if let Some(max) = max_len {
        if utf16_len(&trimmed) as f64 > max {
            return Err(RenderError::new(format!(
                "{label} is longer than {} characters.",
                number_text(max)
            )));
        }
    }
    let mut s = strip_controls(&trimmed);
    let default_from = get(Some(f), "default_from");
    if s.is_empty() && truthy(default_from) {
        s = values
            .get(&to_js_string(default_from))
            .map_or_else(String::new, Val::to_js_string);
        if truthy(get(Some(f), "clean_default")) {
            if truthy(strip) {
                let re = compile(&to_js_string(strip))?;
                s = trim(&collapse_spaces(&replace_with(&re, &s, "")?)).to_string();
            }
            for r in as_list(get(Some(f), "replace")) {
                let re = compile(&pattern_source(get(Some(r), "pattern")))?;
                s = replace_with(&re, &s, &to_js_string(get(Some(r), "with")))?;
            }
            if let Some(max) = max_len {
                s = utf16_prefix(&s, max as usize);
            }
            s = strip_controls(&s);
        }
    }
    if s.is_empty() {
        if let Some(d) = get(Some(f), "default") {
            s = to_js_string(Some(d));
        }
    }
    let generate = get(Some(f), "generate").filter(|v| truthy(Some(v)));
    if s.is_empty() {
        if let Some(n) = generate {
            s = random_token(to_number(Some(n)) as usize, rng)?;
        }
    }
    if s.is_empty() && truthy(get(Some(f), "required")) {
        return Err(RenderError::new(format!("{label} is required.")));
    }
    Ok(s)
}

/// `f.label ?? f.key`.
fn label_of(f: &Value, key: &str) -> String {
    match get(Some(f), "label") {
        None | Some(Value::Null) => key.to_string(),
        Some(l) => to_js_string(Some(l)),
    }
}

/// `number` as JS prints it, for an error message.
fn number_text(n: f64) -> String {
    crate::js::number_to_string(n)
}

/// `new RegExp(r.pattern)` source: an absent pattern is the empty pattern.
fn pattern_source(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(p) => to_js_string(Some(p)),
    }
}

/// `String.prototype.split(/[\s,;]+/).filter(Boolean)`.
fn split_ids(text: &str) -> Vec<&str> {
    text.split(|c: char| crate::js::is_space(c) || c == ',' || c == ';')
        .filter(|p| !p.is_empty())
        .collect()
}

/// The id in a Workshop link: the first `?id=` or `&id=` followed by digits.
fn workshop_id_in_link(part: &str) -> Option<String> {
    let b = part.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c != b'?' && c != b'&' {
            continue;
        }
        if let Some(after) = b[i + 1..].strip_prefix(b"id=") {
            let n = after.iter().take_while(|d| d.is_ascii_digit()).count();
            if n > 0 {
                return Some(String::from_utf8_lossy(&after[..n]).into_owned());
            }
        }
    }
    None
}

/// `ALNUM` of the Node code: the characters a generated token is drawn from.
const ALNUM: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// `randomToken(len)`: rejection sampling over random bytes (a byte of 248 or more is skipped).
fn random_token(len: usize, rng: &mut dyn RandomSource) -> Result<String, RenderError> {
    let mut out = String::with_capacity(len);
    while out.len() < len {
        let mut buf = vec![0u8; len];
        rng.fill(&mut buf)?;
        for b in buf {
            if b < 248 && out.len() < len {
                out.push(char::from(ALNUM[usize::from(b) % 62]));
            }
        }
    }
    Ok(out)
}

/// A value unless it is JS `null` (the `??` of the pack code).
fn defined(v: Option<&Value>) -> Option<&Value> {
    v.filter(|x| !x.is_null())
}

fn compile(source: &str) -> Result<JsRegex, RenderError> {
    JsRegex::new(source, false).map_err(RenderError::new)
}

fn replace_with(re: &JsRegex, text: &str, with: &str) -> Result<String, RenderError> {
    re.replace_all(text, with).map_err(RenderError::new)
}

/// `fill(template, values)`: `{{` and `}}` are braces, `{name|filter}` is a value through escaping filters.
pub fn fill(template: &str, values: &Values) -> Result<String, RenderError> {
    fill_with(template, values, None)
}

/// [`fill`] where `item` (the current entry of an `each` line) is in scope as `{item}`.
fn fill_with(template: &str, values: &Values, item: Option<&str>) -> Result<String, RenderError> {
    let cs: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '{' && cs.get(i + 1) == Some(&'{') {
            out.push('{');
            i += 2;
        } else if c == '}' && cs.get(i + 1) == Some(&'}') {
            out.push('}');
            i += 2;
        } else if c == '{' {
            let Some(rel) = cs[i + 1..].iter().position(|&x| x == '}') else {
                return Err(RenderError::new("unclosed { in a template"));
            };
            let end = i + 1 + rel;
            let inner: String = cs[i + 1..end].iter().collect();
            let mut parts = inner.split('|');
            let name = parts.next().unwrap_or_default();
            let mut val = match (name, item) {
                ("item", Some(item)) => item.to_string(),
                _ => values.get(name).map_or_else(String::new, Val::to_js_string),
            };
            for filter in parts {
                val = apply_filter(filter, &val)?;
            }
            out.push_str(&val);
            i = end + 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    Ok(out)
}

/// A template that is a pack value: text is filled, anything else (not a template) renders as nothing.
fn fill_value(
    t: Option<&Value>,
    values: &Values,
    item: Option<&str>,
) -> Result<String, RenderError> {
    match str_of(t) {
        Some(s) => fill_with(s, values, item),
        None => Ok(String::new()),
    }
}

/// `FILTERS[name](value)`.
fn apply_filter(name: &str, val: &str) -> Result<String, RenderError> {
    match name {
        "json" => {
            let quoted = json_string(val);
            Ok(quoted
                .get(1..quoted.len() - 1)
                .unwrap_or_default()
                .to_string())
        }
        "xml" => Ok(val
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")),
        _ => Err(RenderError::new("FILTERS[fl] is not a function")),
    }
}

/// `condOk`: every `when` key is truthy and every `unless` key is falsy.
fn cond_ok(c: Option<&Value>, values: &Values) -> bool {
    let truthy_key = |k: &&Value| values.get(&to_js_string(Some(k))).is_some_and(Val::truthy);
    as_list(get(c, "when")).iter().all(truthy_key)
        && !as_list(get(c, "unless")).iter().any(truthy_key)
}

/// The launch for one OS (`buildLaunch`): the os table's exe and args win over the shared ones.
pub fn build_launch(pack: &Value, values: &Values, os: &str) -> Result<PackLaunch, RenderError> {
    let l = get(Some(pack), "launch");
    let own = match get(l, os) {
        Some(o @ Value::Object(_)) => Some(o),
        _ => None,
    };
    let exe = defined(get(own, "exe")).or(defined(get(l, "exe")));
    let Some(exe) = exe else {
        let id = to_js_string(get(get(Some(pack), "game"), "id"));
        return Err(RenderError::new(format!(
            "Game {id} has no launch for {os}."
        )));
    };
    let templates = arr(defined(get(own, "args")).or(defined(get(l, "args"))));
    let conditional: Vec<&Value> = arr(get(l, "args_if"))
        .iter()
        .chain(arr(get(own, "args_if")).iter())
        .collect();
    let mut args = Vec::new();
    for t in templates {
        if let Value::String(s) = t {
            args.push(fill_with(s, values, None)?);
        } else if cond_ok(Some(t), values) {
            for a in as_list(get(Some(t), "arg")) {
                args.push(fill_value(Some(a), values, None)?);
            }
        }
    }
    for c in conditional {
        if cond_ok(Some(c), values) {
            for a in as_list(get(Some(c), "arg")) {
                args.push(fill_value(Some(a), values, None)?);
            }
        }
    }
    let env = merged_env(get(l, "env"), get(own, "env"), values)?;
    let cwd = match defined(get(l, "cwd")) {
        Some(v) => to_js_string(Some(v)),
        None => String::new(),
    };
    Ok(PackLaunch {
        exe: to_js_string(Some(exe)),
        cwd,
        args,
        env,
    })
}

/// `{ ...shared.env, ...os.env }` with each value filled. Keys keep the position of their first occurrence.
fn merged_env(
    base: Option<&Value>,
    over: Option<&Value>,
    values: &Values,
) -> Result<Vec<(String, String)>, RenderError> {
    let mut merged: Vec<(String, &Value)> = Vec::new();
    for source in [base, over] {
        for (k, v) in entries_of(source) {
            match merged.iter_mut().find(|(mk, _)| mk == k) {
                Some(slot) => slot.1 = v,
                None => merged.push((k.to_string(), v)),
            }
        }
    }
    merged
        .into_iter()
        .map(|(k, v)| Ok((k, fill_value(Some(v), values, None)?)))
        .collect()
}

/// The config files to write (`buildConfigFiles`): the `[[config_file]]` tables whose condition holds.
pub fn build_config_files(
    pack: &Value,
    values: &Values,
) -> Result<Vec<PackConfigFile>, RenderError> {
    let mut out = Vec::new();
    for c in arr(get(Some(pack), "config_file")) {
        if !cond_ok(Some(c), values) {
            continue;
        }
        let eol = if str_of(get(Some(c), "eol")) == Some("lf") {
            "\n"
        } else {
            "\r\n"
        };
        let tail: Vec<String> = if get(Some(c), "final_newline") == Some(&Value::Bool(false)) {
            Vec::new()
        } else {
            vec![String::new()]
        };
        let mut lines: Vec<String> = Vec::new();
        if str_of(get(Some(c), "kind")) == Some("lines") {
            for ln in arr(get(Some(c), "lines")) {
                if str_of(Some(ln)).is_some() {
                    lines.push(fill_value(Some(ln), values, None)?);
                } else if cond_ok(Some(ln), values) {
                    let text = get(Some(ln), "text");
                    match get(Some(ln), "each") {
                        None => lines.push(fill_value(text, values, None)?),
                        Some(each) => {
                            let source = values
                                .get(&to_js_string(Some(each)))
                                .map_or_else(String::new, Val::to_js_string);
                            let mut parts = Vec::new();
                            for item in source.split(',').filter(|s| !s.is_empty()) {
                                parts.push(fill_value(text, values, Some(item))?);
                            }
                            match get(Some(ln), "sep") {
                                Some(sep) => lines.push(parts.join(&to_js_string(Some(sep)))),
                                None => lines.extend(parts),
                            }
                        }
                    }
                }
            }
            lines.extend(tail);
        } else {
            lines.push(format!("[{}]", to_js_string(get(Some(c), "section"))));
            for (k, v) in entries_of(get(Some(c), "defaults")) {
                lines.push(format!("{k}={}", fill_value(Some(v), values, None)?));
            }
            lines.extend(tail);
        }
        let path = fill_value(get(Some(c), "path"), values, None)?;
        let problem = crate::validate::rel_problem_str(&path);
        if problem.is_some() || path.is_empty() {
            return Err(RenderError::new(format!(
                "config_file path \"{path}\" {}",
                problem.unwrap_or("is empty")
            )));
        }
        out.push(PackConfigFile {
            path,
            content: lines.join(eol),
        });
    }
    Ok(out)
}

/// The warnings whose condition holds (`buildWarnings`), filled.
pub fn build_warnings(pack: &Value, values: &Values) -> Result<Vec<String>, RenderError> {
    let mut out = Vec::new();
    for w in arr(get(Some(pack), "warning")) {
        if cond_ok(Some(w), values) {
            out.push(fill_value(get(Some(w), "text"), values, None)?);
        }
    }
    Ok(out)
}

/// The saved entry fields (`buildEntryFields`), or `None` for a pack without `[entry]`.
pub fn build_entry_fields(
    pack: &Value,
    values: &Values,
) -> Result<Option<EntryFields>, RenderError> {
    let Some(en) = get(Some(pack), "entry").filter(|e| truthy(Some(e))) else {
        return Ok(None);
    };
    let config_paths = if truthy(get(Some(en), "config_paths")) {
        let mut pairs = Vec::new();
        for (k, v) in entries_of(get(Some(en), "config_paths")) {
            pairs.push((k.to_string(), fill_value(Some(v), values, None)?));
        }
        Some(pairs)
    } else {
        None
    };
    let mut extra = Vec::new();
    for (k, t) in entries_of(get(Some(en), "extra")) {
        let whole = str_of(Some(t)).and_then(whole_placeholder);
        let value = match whole.and_then(|name| values.get(name)) {
            Some(v) => v.clone(),
            None => Val::Str(fill_value(Some(t), values, None)?),
        };
        extra.push((k.to_string(), value));
    }
    let session_name = match get(Some(en), "session_name") {
        Some(t) => {
            let filled = trim(&fill_value(Some(t), values, None)?).to_string();
            if filled.is_empty() {
                Some(
                    values
                        .get("name")
                        .map_or_else(String::new, Val::to_js_string),
                )
            } else {
                Some(filled)
            }
        }
        None => None,
    };
    let config_path = match get(Some(en), "config_path") {
        Some(t) => Some(fill_value(Some(t), values, None)?),
        None => None,
    };
    let working_dir = match get(Some(en), "working_dir") {
        Some(t) => fill_value(Some(t), values, None)?,
        None => String::new(),
    };
    Ok(Some(EntryFields {
        start_script: str_of(get(Some(en), "start_script")).map(str::to_string),
        config_path,
        config_paths,
        session_name,
        query_port: truthy(get(Some(en), "query_port")),
        server_password: truthy(get(Some(en), "server_password")),
        working_dir,
        extra,
    }))
}

/// `^\{([A-Za-z_][A-Za-z0-9_]*)\}$`: the name when the whole template is one placeholder.
fn whole_placeholder(t: &str) -> Option<&str> {
    let name = t.strip_prefix('{')?.strip_suffix('}')?;
    let mut chars = name.chars();
    let first_ok = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_');
    (first_ok && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(name)
}

/// The save-before-stop console (`buildStop`), or `None` when the pack has no `[stop]` or the port is not a port.
pub fn build_stop(pack: &Value, values: &Values) -> Option<PackStop> {
    let st = get(Some(pack), "stop").filter(|s| truthy(Some(s)))?;
    let port = values
        .get(&to_js_string(get(Some(st), "telnet_port")))
        .map_or(f64::NAN, Val::to_number);
    if !(port.fract() == 0.0 && (1.0..=65535.0).contains(&port)) {
        return None;
    }
    Some(PackStop {
        telnet_port: port as u16,
        telnet_save_command: trim(&to_js_string(get(Some(st), "telnet_command"))).to_string(),
    })
}

/// The install steps to run (`buildInstallSteps`), with templates filled and conditions applied.
pub fn build_install_steps(
    pack: &Value,
    values: &Values,
) -> Result<Vec<PackInstallStep>, RenderError> {
    let mut out = Vec::new();
    for s in arr(get(Some(pack), "install_step")) {
        if !cond_ok(Some(s), values) {
            continue;
        }
        let step = match str_of(get(Some(s), "type")) {
            Some("copy_if_missing") => {
                let guard = get(Some(s), "guard").filter(|g| truthy(Some(g)));
                PackInstallStep::CopyIfMissing {
                    from: fill_value(get(Some(s), "from"), values, None)?,
                    to: fill_value(get(Some(s), "to"), values, None)?,
                    guard: match guard {
                        Some(g) => Some(fill_value(Some(g), values, None)?),
                        None => None,
                    },
                }
            }
            Some("ini_set") => PackInstallStep::IniSet {
                path: fill_value(get(Some(s), "path"), values, None)?,
                section: get(Some(s), "section").cloned().unwrap_or(Value::Null),
                set: filled_pairs(get(Some(s), "set"), values)?,
                create: truthy(get(Some(s), "create")),
            },
            Some("line_set") => {
                let create = if truthy(get(Some(s), "create")) {
                    let mut lines = Vec::new();
                    for x in arr(get(Some(s), "create")) {
                        lines.push(fill_value(Some(x), values, None)?);
                    }
                    Some(lines)
                } else {
                    None
                };
                PackInstallStep::LineSet {
                    path: fill_value(get(Some(s), "path"), values, None)?,
                    set: filled_pairs(get(Some(s), "set"), values)?,
                    create,
                }
            }
            Some("workshop_download") => PackInstallStep::WorkshopDownload {
                app_id: to_js_string(get(Some(s), "app_id")),
                ids: values
                    .get(&to_js_string(get(Some(s), "ids")))
                    .map_or_else(String::new, Val::to_js_string),
                to: fill_value(get(Some(s), "to"), values, None)?,
                layout: get(Some(s), "layout").cloned().unwrap_or(Value::Null),
                expect: get(Some(s), "expect")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
                note: get(Some(s), "note")
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new())),
            },
            Some("web_install") => PackInstallStep::WebInstall {
                resolver: get(Some(s), "resolver").cloned().unwrap_or(Value::Null),
                file_name: get(Some(s), "file_name").cloned().unwrap_or(Value::Null),
            },
            _ => return Err(RenderError::new("unknown install step type")),
        };
        out.push(step);
    }
    Ok(out)
}

fn filled_pairs(
    set: Option<&Value>,
    values: &Values,
) -> Result<Vec<(String, String)>, RenderError> {
    let mut pairs = Vec::new();
    for (k, v) in entries_of(set) {
        pairs.push((k.to_string(), fill_value(Some(v), values, None)?));
    }
    Ok(pairs)
}

/// The pack as it reads on this OS. A native server can run under another program name and keep its settings in another
/// folder: `[launch.<os>]` may give `process_name`, and `paths`, whose keys are replaced by their values in the paths of
/// the config files and of the entry's settings file.
pub fn for_os(pack: &Value, os: &str) -> Value {
    let mut out = pack.clone();
    let Some(own) = pack.get("launch").and_then(|l| l.get(os)) else {
        return out;
    };
    if let Some(name) = own.get("process_name") {
        if let Some(game) = out.get_mut("game").and_then(Value::as_object_mut) {
            game.insert("process_name".to_string(), name.clone());
        }
    }
    let Some(paths) = own.get("paths").and_then(Value::as_object) else {
        return out;
    };
    let moved = |value: &mut Value| {
        if let Value::String(text) = value {
            for (from, to) in paths {
                if let Some(to) = to.as_str() {
                    *text = text.replace(from, to);
                }
            }
        }
    };
    if let Some(files) = out.get_mut("config_file").and_then(Value::as_array_mut) {
        files
            .iter_mut()
            .filter_map(|f| f.get_mut("path"))
            .for_each(moved);
    }
    if let Some(entry) = out.get_mut("entry") {
        if let Some(path) = entry.get_mut("config_path") {
            moved(path);
        }
        if let Some(named) = entry.get_mut("config_paths").and_then(Value::as_object_mut) {
            named.values_mut().for_each(moved);
        }
    }
    out
}

/// Does the pack have a program for this OS (`supportsOs`)?
pub fn supports_os(pack: &Value, os: &str) -> bool {
    let l = get(Some(pack), "launch");
    if truthy(get(get(l, os), "exe")) && is_object_value(get(l, os)) {
        return true;
    }
    let exe = get(l, "exe");
    truthy(exe) && (os != "linux" || !ends_with_program_ext(&to_js_string(exe)))
}

fn is_object_value(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_)))
}

/// `/.(exe|bat|cmd)$/i`: a Windows program name (a character before the extension, BMP only, as JS sees it).
fn ends_with_program_ext(s: &str) -> bool {
    let cs: Vec<char> = s.chars().collect();
    if cs.len() < 4 {
        return false;
    }
    let ext: String = cs[cs.len() - 3..]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    let before = cs[cs.len() - 4];
    matches!(ext.as_str(), "exe" | "bat" | "cmd")
        && (before as u32) <= 0xffff
        && !matches!(before, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `quoteArg`: one argument quoted so Windows' CommandLineToArgvW reads back the same string. In `-Key=value` only
/// the value is quoted (`-Key="a b"`), because Unreal and Source games search the raw command line for `-Key=`.
pub fn quote_arg(arg: &str) -> String {
    if let Some((prefix, value)) = split_keyed(arg) {
        return format!("{prefix}{}", quote_value(value));
    }
    quote_value(arg)
}

/// `quoteArgv`: the arguments quoted and joined with spaces.
pub fn quote_argv<S: AsRef<str>>(argv: &[S]) -> String {
    argv.iter()
        .map(|a| quote_arg(a.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `^(--?[A-Za-z][A-Za-z0-9_.]*=)([\s\S]*)$`: the `-Key=` prefix and the value after it.
fn split_keyed(s: &str) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    let mut i = 1;
    if b.first() != Some(&b'-') {
        return None;
    }
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    if !b.get(i).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    i += 1;
    while b
        .get(i)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'.')
    {
        i += 1;
    }
    if b.get(i) != Some(&b'=') {
        return None;
    }
    Some((&s[..=i], &s[i + 1..]))
}

fn quote_value(s: &str) -> String {
    if !s.is_empty() && !s.chars().any(|c| crate::js::is_space(c) || c == '"') {
        return s.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0usize;
    for ch in s.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            other => {
                out.push_str(&"\\".repeat(slashes));
                out.push(other);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn plain_and_empty_arguments_are_not_quoted_unless_needed() {
        assert_eq!(quote_arg("abc"), "abc");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg("a\tb"), "\"a\tb\"");
        // A non-breaking space is whitespace to JavaScript's \s, so it is quoted too.
        assert_eq!(quote_arg("a\u{a0}b"), "\"a\u{a0}b\"");
    }

    #[test]
    fn backslashes_before_a_quote_are_doubled_and_the_quote_escaped() {
        // a"b -> "a\"b"
        assert_eq!(quote_arg("a\"b"), "\"a\\\"b\"");
        // a\"b (one backslash then a quote) -> the backslash count is 2n+1 = 3 before the quote
        assert_eq!(quote_arg("a\\\"b"), "\"a\\\\\\\"b\"");
        // a\\"b (two backslashes then a quote) -> 2*2+1 = 5 backslashes before the quote
        assert_eq!(quote_arg("a\\\\\"b"), "\"a\\\\\\\\\\\"b\"");
    }

    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        // a b\ -> "a b\\"
        assert_eq!(quote_arg("a b\\"), "\"a b\\\\\"");
        // a b\\ -> "a b\\\\"
        assert_eq!(quote_arg("a b\\\\"), "\"a b\\\\\\\\\"");
        // A backslash with no space or quote needs no quotes and is not doubled.
        assert_eq!(quote_arg("a\\b"), "a\\b");
        // Backslashes inside a quoted value that are not trailing stay single.
        assert_eq!(quote_arg("a\\b c"), "\"a\\b c\"");
    }

    #[test]
    fn keyed_arguments_quote_only_the_value() {
        assert_eq!(quote_arg("-Key=a b"), "-Key=\"a b\"");
        assert_eq!(quote_arg("--Name.x_1=a b"), "--Name.x_1=\"a b\"");
        assert_eq!(quote_arg("-Key=abc"), "-Key=abc");
        assert_eq!(quote_arg("-Key="), "-Key=\"\"");
        assert_eq!(quote_arg("-Key=a\"b"), "-Key=\"a\\\"b\"");
        // Not a keyed form: the dash must be followed by a letter, and the name must end with '='.
        assert_eq!(quote_arg("-1=a b"), "\"-1=a b\"");
        assert_eq!(quote_arg("-Key a b"), "\"-Key a b\"");
    }

    #[test]
    fn argv_is_joined_with_spaces() {
        assert_eq!(
            quote_argv(&["-log", "-SteamServerName=Srv One", ""]),
            "-log -SteamServerName=\"Srv One\" \"\""
        );
    }

    #[test]
    fn generated_tokens_use_rejection_sampling() {
        struct Fixed(Vec<u8>, usize);
        impl RandomSource for Fixed {
            fn fill(&mut self, buf: &mut [u8]) -> Result<(), RenderError> {
                for b in buf.iter_mut() {
                    *b = self.0[self.1 % self.0.len()];
                    self.1 += 1;
                }
                Ok(())
            }
        }
        // 248 and 255 are rejected; 0 maps to 'A', 61 to '9'.
        let mut rng = Fixed(vec![248, 0, 255, 61], 0);
        assert_eq!(random_token(3, &mut rng).unwrap(), "A9A");
    }
}

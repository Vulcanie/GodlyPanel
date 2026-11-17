// Game packs: declarative game definitions (TOML, schema v1) and the pure functions that turn one plus a server's
// settings into a launch (exe, cwd, argv, env) and its config files. No shell is involved anywhere: the launch is an
// argv array, so no value a person types can change what runs. See docs/game-packs/schema-v1.md.
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { parse as parseToml } from "smol-toml";
import { validateModBlock } from "../data/modBlock.js";

export const SCHEMA_VERSION = 1;
const OSES = ["windows", "linux"];
const FIELD_TYPES = ["text", "password", "int", "bool", "enum", "ids"];
// Escaping filters usable in a template as {key|json}. Applied left to right.
const FILTERS = {
	json: (s) => JSON.stringify(s).slice(1, -1),
	xml: (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&apos;"),
};
const INSTALL_STEP_TYPES = {
	copy_if_missing: ["from", "to"],
	ini_set: ["path", "section", "set"],
	line_set: ["path", "set"],
	web_install: ["resolver", "file_name"],
	workshop_download: ["app_id", "ids", "to", "layout"],
};
const WORKSHOP_LAYOUTS = ["vpk", "folder"];
// Names the panel supplies for every server, usable in templates without declaring a field.
const BUILTINS = ["name", "installDir", "steamCmdExe", "slug"];
const KEY_RE = /^[A-Za-z][A-Za-z0-9_]*$/;
const CONTROL_CHARS = /[\u0000-\u001f\u007f]/g;
// Server-entry keys the panel sets itself; [entry.extra] may not override them.
const ENTRY_RESERVED = ["name", "type", "method", "host", "port", "queryPort", "sessionName", "serverPassword", "configPath", "configPaths", "startScriptPath", "workingDir", "processName", "steamCmdPath", "installDir", "updateAppId", "autoUpdate"];

export class PackError extends Error {
	constructor(file, problems) {
		super(`Game pack ${file}: ${problems.join("; ")}`);
		this.file = file;
		this.problems = problems;
	}
}

const isObj = (v) => v !== null && typeof v === "object" && !Array.isArray(v);

/** Placeholders used in a template string, as { name, filters }. `{{` and `}}` are literal braces. */
function placeholdersOf(template) {
	const found = [];
	for (const m of template.replace(/\{\{|\}\}/g, "").matchAll(/\{([^{}]*)\}/g)) {
		const [name, ...filters] = m[1].split("|");
		found.push({ name, filters });
	}
	return found;
}

const asList = (v) => (v === undefined ? [] : Array.isArray(v) ? v : [v]);
/** `when` / `unless` may each be one key or a list of keys; every `when` key must be set and every `unless` key unset. */
const condKeys = (c) => [...asList(c?.when), ...asList(c?.unless)];
const condOk = (c, values) => asList(c.when).every((k) => truthy(values[k])) && asList(c.unless).every((k) => !truthy(values[k]));

function relPathProblem(p) {
	if (typeof p !== "string") return "must be a string";
	if (p === "") return null; // the install root itself
	if (/^([a-zA-Z]:|[\\/])/.test(p)) return "must be relative to the install folder";
	if (p.includes("\\")) return "must use forward slashes";
	if (p.split("/").includes("..")) return "must not contain ..";
	return null;
}

/** The download resolvers a pack may name in [install.web] (see services/webResolvers.js). */
export const WEB_RESOLVERS = ["mojangServerJar", "terrariaServerZip"];
const WEB_KINDS = ["file", "zip"];
const EXTRA_KINDS = ["msi"];

/** Problems with an [install.web] table: what the panel downloads from the web (after the person agrees) instead of through Steam. */
function webInstallProblems(w) {
	const bad = [];
	if (!isObj(w)) return ["install.web must be a table"];
	const where = "install.web";
	if (!WEB_RESOLVERS.includes(w.resolver)) bad.push(`${where}.resolver must be one of ${WEB_RESOLVERS.join(", ")}`);
	for (const k of ["version", "label"]) if (typeof w[k] !== "string" || !w[k]) bad.push(`${where}.${k} is required`);
	if (!WEB_KINDS.includes(w.kind)) bad.push(`${where}.kind must be one of ${WEB_KINDS.join(", ")}`);
	if (w.kind === "file") {
		const pp = relPathProblem(w.file_name);
		if (pp || !w.file_name) bad.push(`${where}.file_name ${pp ?? "is required"}`);
	}
	if (w.expect !== undefined) {
		if (!Array.isArray(w.expect)) bad.push(`${where}.expect must be a list of paths`);
		else for (const e of w.expect) if (relPathProblem(e) || !e) bad.push(`${where}.expect has a bad path`);
	}
	if (w.extra !== undefined && !Array.isArray(w.extra)) bad.push(`${where}.extra must be an array of tables`);
	for (const [i, x] of (Array.isArray(w.extra) ? w.extra : []).entries()) {
		const xw = `${where}.extra[${i}]`;
		if (!isObj(x)) {
			bad.push(`${xw} must be a table`);
			continue;
		}
		for (const k of ["label", "why", "url", "sha256", "signer", "pick"]) if (typeof x[k] !== "string" || !x[k]) bad.push(`${xw}.${k} is required`);
		if (!EXTRA_KINDS.includes(x.kind)) bad.push(`${xw}.kind must be one of ${EXTRA_KINDS.join(", ")}`);
		if (!(Array.isArray(x.hosts) && x.hosts.length && x.hosts.every((h) => typeof h === "string" && h))) bad.push(`${xw}.hosts must be a list of host names`);
		if (!Number.isInteger(x.bytes) || x.bytes <= 0) bad.push(`${xw}.bytes must be a positive integer`);
		if (typeof x.sha256 === "string" && !/^[0-9a-f]{64}$/.test(x.sha256)) bad.push(`${xw}.sha256 must be 64 lowercase hex digits`);
		if (typeof x.pick === "string") {
			try {
				new RegExp(x.pick, "i");
			} catch {
				bad.push(`${xw}.pick is not a valid regular expression`);
			}
		}
		if (!Array.isArray(x.expect) || x.expect.some((e) => typeof e !== "string" || !e)) bad.push(`${xw}.expect must be a list of file names`);
		const into = relPathProblem(x.into);
		if (into) bad.push(`${xw}.into ${into}`);
	}
	return bad;
}

/** [ui]: what the create-server form shows for this game (field order, labels, map list). */
function uiProblems(ui) {
	const bad = [];
	if (!isObj(ui)) return ["[ui] must be a table"];
	if (!(Array.isArray(ui.fields) && ui.fields.every((k) => typeof k === "string" && KEY_RE.test(k)))) bad.push("ui.fields must be a list of field keys");
	if (ui.session_is_address !== undefined && typeof ui.session_is_address !== "boolean") bad.push("ui.session_is_address must be true or false");
	if (ui.field_meta !== undefined) {
		if (!isObj(ui.field_meta)) bad.push("ui.field_meta must be a table");
		else for (const [k, m] of Object.entries(ui.field_meta)) if (!isObj(m) || typeof m.label !== "string" || typeof m.type !== "string") bad.push(`ui.field_meta.${k} needs a label and a type`);
	}
	if (ui.map_choices !== undefined) {
		if (!(Array.isArray(ui.map_choices) && ui.map_choices.every((c) => isObj(c) && typeof c.code === "string" && typeof c.label === "string"))) bad.push("ui.map_choices must be a list of { code, label }");
	}
	return bad;
}

/** Validate a parsed pack. Returns the list of problems (empty when valid). */
export function validatePack(pack) {
	const bad = [];
	if (!isObj(pack)) return ["not a table"];
	if (pack.schema !== SCHEMA_VERSION) bad.push(`schema must be ${SCHEMA_VERSION}`);

	const game = pack.game;
	if (!isObj(game)) bad.push("[game] is missing");
	else {
		if (!/^[a-z0-9][a-z0-9-]*$/.test(game.id ?? "")) bad.push("game.id must be lowercase letters, digits and dashes");
		for (const k of ["name", "type", "method"]) if (typeof game[k] !== "string" || !game[k]) bad.push(`game.${k} is required`);
	}

	const known = new Set(BUILTINS);
	const fields = pack.field ?? [];
	const ports = pack.port ?? [];
	if (!Array.isArray(fields)) bad.push("[[field]] must be an array of tables");
	if (!Array.isArray(ports)) bad.push("[[port]] must be an array of tables");
	for (const f of Array.isArray(fields) ? fields : []) {
		if (!isObj(f) || !KEY_RE.test(f.key ?? "")) {
			bad.push("every field needs a key like sessionName");
			continue;
		}
		if (known.has(f.key)) bad.push(`duplicate or reserved key ${f.key}`);
		known.add(f.key);
		if (!FIELD_TYPES.includes(f.type)) bad.push(`field ${f.key}: type must be one of ${FIELD_TYPES.join(", ")}`);
		if (f.type === "int") {
			for (const k of ["min", "max", "default"]) if (f[k] !== undefined && !Number.isInteger(f[k])) bad.push(`field ${f.key}: ${k} must be an integer`);
			if (f.min !== undefined && f.max !== undefined && f.min > f.max) bad.push(`field ${f.key}: min is above max`);
			if (f.overflow !== undefined && !['clamp', 'default'].includes(f.overflow)) bad.push(`field ${f.key}: overflow must be clamp or default`);
		}
		if (f.type === "enum" && !(Array.isArray(f.values) && f.values.length && f.values.every((v) => typeof v === "string"))) bad.push(`field ${f.key}: enum needs values`);
		if (f.clean_default !== undefined && typeof f.clean_default !== "boolean") bad.push(`field ${f.key}: clean_default must be true or false`);
		if (f.default_from !== undefined && typeof f.default_from !== "string") bad.push(`field ${f.key}: default_from must be a key`);
		if (f.choices !== undefined && !(Array.isArray(f.choices) && f.choices.every((c) => typeof c === 'string'))) bad.push(`field ${f.key}: choices must be a list of strings`);
		if (f.required !== undefined && typeof f.required !== "boolean") bad.push(`field ${f.key}: required must be true or false`);
		if (f.max_len !== undefined && !(Number.isInteger(f.max_len) && f.max_len > 0)) bad.push(`field ${f.key}: max_len must be a positive integer`);
		if (f.strip !== undefined) {
			try {
				new RegExp(f.strip);
			} catch {
				bad.push(`field ${f.key}: strip is not a valid regular expression`);
			}
		}
		if (f.pattern !== undefined) {
			try {
				new RegExp(f.pattern);
			} catch {
				bad.push(`field ${f.key}: pattern is not a valid regular expression`);
			}
		}
		if (f.replace !== undefined) {
			for (const r of asList(f.replace)) {
				try {
					new RegExp(r?.pattern);
				} catch {
					bad.push(`field ${f.key}: replace needs { pattern, with } with a valid regular expression`);
				}
				if (typeof r?.with !== "string") bad.push(`field ${f.key}: replace.with must be a string`);
			}
		}
		if (f.generate !== undefined && !(Number.isInteger(f.generate) && f.generate > 0 && f.generate <= 128)) bad.push(`field ${f.key}: generate must be a length from 1 to 128`);
		if (f.max_items !== undefined && !(Number.isInteger(f.max_items) && f.max_items > 0)) bad.push(`field ${f.key}: max_items must be a positive integer`);
	}
	for (const p of Array.isArray(ports) ? ports : []) {
		if (!isObj(p) || !KEY_RE.test(p.key ?? "")) {
			bad.push("every port needs a key like queryPort");
			continue;
		}
		if (known.has(p.key)) bad.push(`duplicate or reserved key ${p.key}`);
		known.add(p.key);
		if (!Number.isInteger(p.default) || p.default < 1 || p.default > 65535) bad.push(`port ${p.key}: default must be 1 to 65535`);
		for (const k of ["min", "max"]) if (p[k] !== undefined && !(Number.isInteger(p[k]) && p[k] >= 1 && p[k] <= 65535)) bad.push(`port ${p.key}: ${k} must be 1 to 65535`);
		if (!(asList(p.proto).length && asList(p.proto).every((x) => ["udp", "tcp"].includes(x)))) bad.push(`port ${p.key}: proto must be udp, tcp or a list of them`);
	}
	const derives = pack.derive ?? [];
	if (!Array.isArray(derives)) bad.push("[[derive]] must be an array of tables");
	for (const d of Array.isArray(derives) ? derives : []) {
		if (!isObj(d) || !KEY_RE.test(d.key ?? "")) {
			bad.push("every derive needs a key like steamPort");
			continue;
		}
		if (!known.has(d.from)) bad.push(`derive ${d.key}: from names unknown key ${d.from}`);
		if (!Number.isInteger(d.add)) bad.push(`derive ${d.key}: add must be an integer`);
		if (known.has(d.key)) bad.push(`duplicate or reserved key ${d.key}`);
		known.add(d.key);
	}
	for (const f of Array.isArray(fields) ? fields : []) {
		if (isObj(f) && f.default_from !== undefined && !known.has(f.default_from)) bad.push(`field ${f.key}: default_from names unknown key ${f.default_from}`);
	}

	const checkTemplate = (where, text, extra = []) => {
		if (typeof text !== "string") {
			bad.push(`${where} must be a string`);
			return;
		}
		if (/[{]/.test(text.replace(/\{\{|\}\}/g, "").replace(/\{[^{}]*\}/g, ""))) bad.push(`${where} has an unclosed {; write {{ for a literal one`);
		for (const { name, filters } of placeholdersOf(text)) {
			if (!known.has(name) && !extra.includes(name)) bad.push(`${where} uses unknown value {${name}}`);
			for (const fl of filters) if (!FILTERS[fl]) bad.push(`${where} uses unknown filter |${fl}`);
		}
	};
	// A when/unless condition: any mix of one key or a list of keys, each naming a known value.
	const checkCond = (where, c, { required = false } = {}) => {
		const keys = condKeys(c);
		if (required && !keys.length) bad.push(`${where} needs when or unless`);
		for (const k of [...asList(c?.when), ...asList(c?.unless)]) if (typeof k !== "string" || !known.has(k)) bad.push(`${where}: condition names unknown key ${k}`);
	};

	// Text built from other values, empty unless its condition holds: a segment of one argv element or line.
	for (const [i, c] of (Array.isArray(pack.compose) ? pack.compose : []).entries()) {
		if (!isObj(c) || !KEY_RE.test(c.key ?? "")) {
			bad.push(`compose[${i}] needs a key`);
			continue;
		}
		checkCond(`compose ${c.key}`, c);
		checkTemplate(`compose ${c.key}.text`, c.text);
		if (known.has(c.key)) bad.push(`duplicate or reserved key ${c.key}`);
		known.add(c.key);
	}

	const launch = pack.launch;
	if (!isObj(launch)) bad.push("[launch] is missing");
	else {
		const cwdProblem = relPathProblem(launch.cwd ?? "");
		if (cwdProblem) bad.push(`launch.cwd ${cwdProblem}`);
		const hasExe = OSES.some((os) => isObj(launch[os]) && typeof launch[os].exe === "string");
		if (!hasExe && typeof launch.exe !== "string") bad.push("launch needs an exe (launch.exe or launch.<os>.exe)");
		for (const os of OSES) {
			if (launch[os] === undefined) continue;
			if (!isObj(launch[os])) bad.push(`launch.${os} must be a table`);
			else {
				const e = relPathProblem(launch[os].exe ?? "x");
				if (e) bad.push(`launch.${os}.exe ${e}`);
				for (const a of launch[os].args ?? []) checkTemplate(`launch.${os}.args`, a);
			}
		}
		for (const [i, a] of (launch.args ?? []).entries()) {
			if (typeof a === "string") checkTemplate("launch.args", a);
			else {
				if (!isObj(a)) bad.push(`launch.args[${i}] must be a string or { when|unless, arg }`);
				else checkCond(`launch.args[${i}]`, a, { required: true });
				for (const t of asList(a?.arg)) checkTemplate(`launch.args[${i}].arg`, t);
			}
		}
		for (const [i, c] of (launch.args_if ?? []).entries()) {
			if (!isObj(c)) bad.push(`launch.args_if[${i}] must be a table`);
			else checkCond(`launch.args_if[${i}]`, c, { required: true });
			for (const a of asList(c?.arg)) checkTemplate(`launch.args_if[${i}].arg`, a);
		}
		for (const [k, v] of Object.entries(launch.env ?? {})) checkTemplate(`launch.env.${k}`, v);
	}

	for (const [i, c] of (pack.config_file ?? []).entries()) {
		const where = `config_file[${i}]`;
		checkCond(where, c ?? {});
		if (c?.final_newline !== undefined && typeof c.final_newline !== "boolean") bad.push(`${where}.final_newline must be true or false`);
		const pp = relPathProblem(typeof c?.path === "string" ? c.path.replace(/{[^{}]*}/g, "x") : c?.path);
		if (pp || c.path === "") bad.push(`${where}.path ${pp ?? "is required"}`);
		if (typeof c?.path === "string") checkTemplate(`${where}.path`, c.path);
		if (c?.kind === "lines") {
			if (!Array.isArray(c.lines) || !c.lines.length) bad.push(`${where}.lines is required`);
			for (const [j, ln] of (Array.isArray(c.lines) ? c.lines : []).entries()) {
				const each = isObj(ln) ? ln.each : undefined;
				if (each !== undefined && !(typeof each === "string" && (pack.field ?? []).some((f) => f.key === each && f.type === "ids"))) bad.push(`${where}.lines[${j}].each must name an ids field`);
				checkTemplate(`${where}.lines[${j}]`, typeof ln === "string" ? ln : ln?.text, each !== undefined ? ["item"] : []);
				if (isObj(ln)) checkCond(`${where}.lines[${j}]`, ln);
				if (isObj(ln) && ln.sep !== undefined && typeof ln.sep !== "string") bad.push(`${where}.lines[${j}].sep must be a string`);
			}
		} else if (c?.kind === "ini") {
			if (typeof c?.section !== "string") bad.push(`${where}.section is required`);
			if (!isObj(c?.defaults)) bad.push(`${where}.defaults is required`);
			else for (const [k, v] of Object.entries(c.defaults)) if (typeof v !== "string") bad.push(`${where}.defaults.${k} must be a string`);
		} else bad.push(`${where}.kind must be ini or lines`);
	}
	for (const [i, b] of (pack.backup ?? []).entries()) {
		if (b?.from_property !== undefined) {
			// The folder name is read from a `key=value` line of a file (Minecraft's level-name); `default` is used when it is missing or unsafe.
			const fp = b.from_property;
			if (!isObj(fp)) bad.push(`backup[${i}].from_property must be a table`);
			else {
				const pf = relPathProblem(fp.file);
				if (pf || fp.file === "") bad.push(`backup[${i}].from_property.file ${pf ?? "is required"}`);
				for (const k of ["key", "default"]) if (typeof fp[k] !== "string" || !fp[k]) bad.push(`backup[${i}].from_property.${k} is required`);
				if (fp.suffix !== undefined && typeof fp.suffix !== "string") bad.push(`backup[${i}].from_property.suffix must be a string`);
			}
			if (b.path !== undefined) bad.push(`backup[${i}] has both path and from_property`);
			continue;
		}
		const pp = relPathProblem(b?.path);
		if (pp || b.path === "") bad.push(`backup[${i}].path ${pp ?? "is required"}`);
	}
	for (const [i, l] of (pack.log ?? []).entries()) {
		const pp = relPathProblem(l?.path);
		if (pp || l.path === "") bad.push(`log[${i}].path ${pp ?? "is required"}`);
		if (!["dir", "file"].includes(l?.kind)) bad.push(`log[${i}].kind must be dir or file`);
	}
	// Metadata the panel reads outside of launching.
	if (isObj(game)) {
		for (const k of ["process_name", "window_mode", "launch_options"]) if (game[k] !== undefined && typeof game[k] !== "string") bad.push(`game.${k} must be a string`);
		if (game.requires_eula !== undefined && typeof game.requires_eula !== "boolean") bad.push("game.requires_eula must be true or false");
		if (game.hidden !== undefined && typeof game.hidden !== "boolean") bad.push("game.hidden must be true or false");
		if (game.description !== undefined && typeof game.description !== "string") bad.push("game.description must be a string");
	}
	// [entry]: how the saved server entry is built from the settings (see packTemplate.js).
	if (pack.entry !== undefined) {
		const en = pack.entry;
		const ENTRY_KEYS = ["start_script", "config_path", "config_paths", "session_name", "query_port", "server_password", "working_dir", "extra"];
		const pathTemplate = (where, text) => {
			checkTemplate(where, text);
			if (typeof text === "string") {
				const pp = relPathProblem(text.replace(/\{[^{}]*\}/g, "x"));
				if (pp) bad.push(`${where} ${pp}`);
			}
		};
		if (!isObj(en)) bad.push("[entry] must be a table");
		else {
			for (const k of Object.keys(en)) if (!ENTRY_KEYS.includes(k)) bad.push(`entry.${k} is not a known key`);
			if (typeof en.start_script !== "string" || !/^[^\\/:*?"<>|\u0000-\u001f]+$/.test(en.start_script)) bad.push("entry.start_script must be a file name");
			for (const k of ["config_path", "working_dir"]) if (en[k] !== undefined) pathTemplate(`entry.${k}`, en[k]);
			if (en.session_name !== undefined) checkTemplate("entry.session_name", en.session_name);
			for (const k of ["query_port", "server_password"]) if (en[k] !== undefined && typeof en[k] !== "boolean") bad.push(`entry.${k} must be true or false`);
			if (en.config_paths !== undefined) {
				if (!isObj(en.config_paths)) bad.push("entry.config_paths must be a table");
				else for (const [k, v] of Object.entries(en.config_paths)) pathTemplate(`entry.config_paths.${k}`, v);
			}
			if (en.extra !== undefined) {
				if (!isObj(en.extra)) bad.push("entry.extra must be a table");
				else {
					for (const [k, v] of Object.entries(en.extra)) {
						if (!KEY_RE.test(k)) bad.push(`entry.extra key ${k} is not a plain name`);
						else if (ENTRY_RESERVED.includes(k)) bad.push(`entry.extra.${k} is set by the panel`);
						checkTemplate(`entry.extra.${k}`, v);
					}
				}
			}
		}
	}
	if (pack.mods !== undefined) {
		for (const m of validateModBlock(pack.mods)) bad.push(`mods: ${m}`);
	}
	if (isObj(pack.install) && pack.install.web !== undefined) bad.push(...webInstallProblems(pack.install.web));
	if (isObj(pack.install)) {
		for (const k of ["branch", "update_mod"]) if (pack.install[k] !== undefined && typeof pack.install[k] !== "string") bad.push(`install.${k} must be a string`);
		const eb = pack.install.estimated_bytes;
		if (eb !== undefined && !(Number.isInteger(eb) && eb > 0)) bad.push("install.estimated_bytes must be a positive integer");
	}
	for (const [i, b] of (pack.backup ?? []).entries()) {
		if (b?.exclude !== undefined && !(Array.isArray(b.exclude) && b.exclude.every((e) => typeof e === "string"))) bad.push(`backup[${i}].exclude must be a list of strings`);
	}
	for (const [i, p] of (pack.implicit_port ?? []).entries()) {
		if (!Number.isInteger(p?.offset) || typeof p?.label !== "string") bad.push(`implicit_port[${i}] needs an integer offset and a label`);
	}
	if (pack.ui !== undefined) bad.push(...uiProblems(pack.ui));
	for (const [i, w] of (pack.warning ?? []).entries()) {
		if (!isObj(w)) bad.push(`warning[${i}] must be a table`);
		else {
			checkCond(`warning[${i}]`, w);
			checkTemplate(`warning[${i}].text`, w.text);
		}
	}
	// [stop]: a console command the panel sends before closing the window so the world is saved first.
	if (pack.stop !== undefined) {
		const st = pack.stop;
		if (!isObj(st)) bad.push("[stop] must be a table");
		else {
			if (typeof st.telnet_port !== "string" || !known.has(st.telnet_port)) bad.push("stop.telnet_port must name a port or field key");
			if (typeof st.telnet_command !== "string" || !st.telnet_command.trim() || /[\x00-\x1f]/.test(st.telnet_command)) {
				bad.push("stop.telnet_command must be one line of text");
			}
		}
	}
	// Install-time steps (run by packInstall.js when a server is created).
	for (const [i, st] of (pack.install_step ?? []).entries()) {
		const where = `install_step[${i}]`;
		const need = INSTALL_STEP_TYPES[st?.type];
		if (!need) {
			bad.push(`${where}.type must be one of ${Object.keys(INSTALL_STEP_TYPES).join(", ")}`);
			continue;
		}
		checkCond(where, st);
		for (const k of need) if (st[k] === undefined) bad.push(`${where}.${k} is required`);
		for (const k of ["path", "from", "to", "guard"]) if (st[k] !== undefined) {
			const pp = relPathProblem(st[k]);
			if (pp) bad.push(`${where}.${k} ${pp}`);
		}
		if (st.type === "workshop_download") {
			if (!/^\d{1,10}$/.test(String(st.app_id))) bad.push(`${where}.app_id must be a Steam app number`);
			if (!WORKSHOP_LAYOUTS.includes(st.layout)) bad.push(`${where}.layout must be one of ${WORKSHOP_LAYOUTS.join(", ")}`);
			const idsField = (pack.field ?? []).find((f) => f.key === st.ids);
			if (!idsField || idsField.type !== "ids") bad.push(`${where}.ids must name a field of type ids`);
			if (st.expect !== undefined && !(Array.isArray(st.expect) && st.expect.every((x) => typeof x === "string" && x && !/[\/]/.test(x)))) {
				bad.push(`${where}.expect must be a list of file or folder names (a leading * allowed)`);
			}
			if (st.note !== undefined && typeof st.note !== "string") bad.push(`${where}.note must be text`);
		}
		if (st.type === "line_set") {
			if (!isObj(st.set)) bad.push(`${where}.set must be a table of Key = "value"`);
			else for (const [k, v] of Object.entries(st.set)) {
				if (!/^[A-Za-z][A-Za-z0-9_.]*$/.test(k)) bad.push(`${where}.set.${k} is not a plain key name`);
				checkTemplate(`${where}.set.${k}`, v);
			}
			if (st.create !== undefined) {
				if (!Array.isArray(st.create) || !st.create.every((x) => typeof x === "string")) bad.push(`${where}.create must be a list of lines`);
				else st.create.forEach((x, j) => checkTemplate(`${where}.create[${j}]`, x));
			}
		}
		if (st.type === "ini_set") {
			if (!isObj(st.set)) bad.push(`${where}.set must be a table of Key = "value"`);
			else for (const [k, v] of Object.entries(st.set)) checkTemplate(`${where}.set.${k}`, v);
			if (st.create !== undefined && typeof st.create !== "boolean") bad.push(`${where}.create must be true or false`);
		}
	}
	return bad;
}

export function parsePack(text, file = "<pack>") {
	let pack;
	try {
		pack = parseToml(text);
	} catch (err) {
		throw new PackError(file, [`not valid TOML: ${err.message}`]);
	}
	const problems = validatePack(pack);
	if (problems.length) throw new PackError(file, problems);
	return pack;
}

export function loadPackFile(file) {
	return parsePack(fs.readFileSync(file, "utf8"), path.basename(file));
}

/** Every `*.toml` in a folder, by game id. Throws on the first invalid pack or a duplicate id. */
export function loadAllPacks(dir) {
	const packs = new Map();
	for (const name of fs.readdirSync(dir).filter((n) => n.endsWith(".toml")).sort()) {
		const pack = loadPackFile(path.join(dir, name));
		if (packs.has(pack.game.id)) throw new PackError(name, [`game id ${pack.game.id} is used twice`]);
		packs.set(pack.game.id, pack);
	}
	return packs;
}

const truthy = (v) => v !== undefined && v !== null && v !== "" && v !== false && v !== 0;

function resolveField(f, raw, values) {
	const v = raw[f.key];
	switch (f.type) {
		case "int": {
			const n = Math.floor(Number(v));
			const fallback = f.default;
			if (!Number.isFinite(n) || (f.min !== undefined && n < f.min)) return fallback;
			if (f.max !== undefined && n > f.max) return f.overflow === "default" ? fallback : f.max;
			return n;
		}
		case "bool":
			return v === true || v === "true" || v === 1 || v === "1";
		case "enum":
			return f.values.includes(String(v)) ? String(v) : (f.default ?? f.values[0]);
		case "ids": {
			// A list of Steam Workshop ids: bare numbers or workshop links, separated by commas or whitespace.
			const items = [];
			for (const part of (v === undefined || v === null ? "" : String(v)).split(/[\s,;]+/).filter(Boolean)) {
				const id = /^\d+$/.test(part) ? part : part.match(/[?&]id=(\d+)/)?.[1];
				if (!id) throw new Error(`${f.label ?? f.key}: "${part.slice(0, 40)}" is not a Workshop id or link.`);
				if (!items.includes(id)) items.push(id);
			}
			if (f.max_items && items.length > f.max_items) throw new Error(`${f.label ?? f.key} can hold at most ${f.max_items} ids.`);
			if (!items.length && f.required) throw new Error(`${f.label ?? f.key} is required.`);
			return items.join(",");
		}
		default: {
			let trimmed = v === undefined || v === null ? "" : String(v).trim();
			if (f.strip) trimmed = trimmed.replace(new RegExp(f.strip, "g"), "").replace(/\s+/g, " ").trim();
			for (const r of asList(f.replace)) trimmed = trimmed.replace(new RegExp(r.pattern, "g"), r.with);
			if (f.pattern && trimmed !== "" && !new RegExp(f.pattern).test(trimmed)) throw new Error(`${f.label ?? f.key} has a character or form this game's config cannot hold.`);
			if (f.max_len && trimmed.length > f.max_len) throw new Error(`${f.label ?? f.key} is longer than ${f.max_len} characters.`);
			let s = trimmed.replace(CONTROL_CHARS, "");
			if (s === "" && f.default_from) {
				s = String(values[f.default_from] ?? "");
				if (f.clean_default) {
					// The fallback gets the same cleaning as a typed value, but is cut instead of refused.
					if (f.strip) s = s.replace(new RegExp(f.strip, "g"), "").replace(/\s+/g, " ").trim();
					for (const r of asList(f.replace)) s = s.replace(new RegExp(r.pattern, "g"), r.with);
					if (f.max_len) s = s.slice(0, f.max_len);
					s = s.replace(CONTROL_CHARS, "");
				}
			}
			if (s === "" && f.default !== undefined) s = String(f.default);
			if (s === "" && f.generate) s = randomToken(f.generate);
			if (s === "" && f.required) throw new Error(`${f.label ?? f.key} is required.`);
			return s;
		}
	}
}

const ALNUM = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
function randomToken(len) {
	let out = "";
	while (out.length < len) for (const b of crypto.randomBytes(len)) if (b < 248 && out.length < len) out += ALNUM[b % 62];
	return out;
}

/** The settings a launch is built from: declared fields and ports cleaned up per their rules, plus the panel's own values. */
export function resolveValues(pack, raw = {}) {
	const values = {};
	for (const k of BUILTINS) if (raw[k] !== undefined) values[k] = String(raw[k]).replace(CONTROL_CHARS, "");
	for (const p of pack.port ?? []) {
		const n = Number(raw[p.key]);
		values[p.key] = Number.isFinite(n) ? n : p.default;
		if ((p.min !== undefined && values[p.key] < p.min) || (p.max !== undefined && values[p.key] > p.max)) throw new Error(`The game port must be a number from ${p.min ?? 1} to ${p.max ?? 65535}.`);
	}
	for (const f of pack.field ?? []) values[f.key] = resolveField(f, raw, values);
	for (const d of pack.derive ?? []) values[d.key] = Number(values[d.from]) + d.add;
	for (const c of pack.compose ?? []) values[c.key] = condOk(c, values) ? fill(c.text, values) : "";
	return values;
}

function fill(template, values) {
	let out = "";
	for (let i = 0; i < template.length; i += 1) {
		const c = template[i];
		if (c === "{" && template[i + 1] === "{") (out += "{"), (i += 1);
		else if (c === "}" && template[i + 1] === "}") (out += "}"), (i += 1);
		else if (c === "{") {
			const end = template.indexOf("}", i);
			const [name, ...filters] = template.slice(i + 1, end).split("|");
			let val = String(values[name] ?? "");
			for (const fl of filters) val = FILTERS[fl](val);
			out += val;
			i = end;
		} else out += c;
	}
	return out;
}

/** The launch for one OS: { exe, cwd, args, env }, with cwd relative to the install folder and exe relative to cwd (forward slashes). */
/** Does the pack have a program to launch on this OS? */
export function supportsOs(pack, os) {
	const l = pack.launch ?? {};
	const own = isObj(l[os]) ? l[os].exe : undefined;
	if (own) return true;
	// A shared program (java, dotnet) runs anywhere; a Windows file name does not run on Linux.
	return Boolean(l.exe) && (os !== "linux" || !/.(exe|bat|cmd)$/i.test(l.exe));
}

export function buildLaunch(pack, values, os = "windows") {
	const l = pack.launch;
	const o = isObj(l[os]) ? l[os] : {};
	const exe = o.exe ?? l.exe;
	if (!exe) throw new Error(`Game ${pack.game.id} has no launch for ${os}.`);
	const templates = [...(o.args ?? l.args ?? [])];
	const conditional = [...(l.args_if ?? []), ...(o.args_if ?? [])];
	const args = [];
	for (const t of templates) {
		if (typeof t === "string") args.push(fill(t, values));
		else if (condOk(t, values)) for (const a of asList(t.arg)) args.push(fill(a, values));
	}
	for (const c of conditional) if (condOk(c, values)) for (const a of asList(c.arg)) args.push(fill(a, values));
	const env = {};
	for (const [k, v] of Object.entries({ ...(l.env ?? {}), ...(o.env ?? {}) })) env[k] = fill(v, values);
	return { exe, cwd: l.cwd ?? "", args, env };
}

/** The config files to write when a server is created: [{ path, content }], path relative to the install folder. */
export function buildConfigFiles(pack, values) {
	return (pack.config_file ?? [])
		.filter((c) => condOk(c, values))
		.map((c) => {
			const eol = c.eol === "lf" ? "\n" : "\r\n";
			const tail = c.final_newline === false ? [] : [""];
			let lines;
			if (c.kind === "lines") {
				lines = [];
				for (const ln of c.lines) {
					if (typeof ln === "string") lines.push(fill(ln, values));
					else if (condOk(ln, values)) {
						if (ln.each === undefined) lines.push(fill(ln.text, values));
						else {
							const items = String(values[ln.each] ?? "").split(",").filter(Boolean);
							const parts = items.map((item) => fill(ln.text, { ...values, item }));
							if (ln.sep !== undefined) lines.push(parts.join(ln.sep));
							else lines.push(...parts);
						}
					}
				}
				lines.push(...tail);
			} else lines = [`[${c.section}]`, ...Object.entries(c.defaults).map(([k, v]) => `${k}=${fill(v, values)}`), ...tail];
			const path = fill(c.path, values);
			const bad = relPathProblem(path);
			if (bad || path === "") throw new Error(`config_file path "${path}" ${bad ?? "is empty"}`);
			return { path, content: lines.join(eol) };
		});
}

/** Warnings to show after the files are written: the text of every `[[warning]]` whose condition holds. */
export function buildWarnings(pack, values) {
	return (pack.warning ?? []).filter((w) => condOk(w, values)).map((w) => fill(w.text, values));
}

/**
 * What the saved server entry holds beyond the panel's own keys, from `[entry]` (paths install-relative, forward slashes):
 * { startScript, configPath, configPaths, sessionName, queryPort, serverPassword, workingDir, extra }.
 * `sessionName` is a string only when `session_name` is set (an empty result falls back to the server name);
 * `extra` values from a whole-value `"{key}"` template keep that value's type.
 */
export function buildEntryFields(pack, values) {
	const en = pack.entry;
	if (!en) return null;
	const configPaths = en.config_paths ? Object.fromEntries(Object.entries(en.config_paths).map(([k, v]) => [k, fill(v, values)])) : null;
	const extra = {};
	for (const [k, t] of Object.entries(en.extra ?? {})) {
		const whole = /^\{([A-Za-z_][A-Za-z0-9_]*)\}$/.exec(t);
		extra[k] = whole && values[whole[1]] !== undefined ? values[whole[1]] : fill(t, values);
	}
	let sessionName;
	if (en.session_name !== undefined) sessionName = fill(en.session_name, values).trim() || String(values.name ?? "");
	return {
		startScript: en.start_script,
		configPath: en.config_path !== undefined ? fill(en.config_path, values) : null,
		configPaths,
		sessionName,
		queryPort: Boolean(en.query_port),
		serverPassword: Boolean(en.server_password),
		workingDir: en.working_dir !== undefined ? fill(en.working_dir, values) : "",
		extra,
	};
}

/** The save-before-stop console of a pack: { telnetPort, telnetSaveCommand }, or null when the pack has no `[stop]`. */
export function buildStop(pack, values) {
	if (!pack.stop) return null;
	const port = Number(values[pack.stop.telnet_port]);
	if (!Number.isInteger(port) || port < 1 || port > 65535) return null;
	return { telnetPort: port, telnetSaveCommand: pack.stop.telnet_command.trim() };
}

/**
 * The install steps to run once the game is installed, with templates filled and conditions applied:
 * copy_if_missing { from, to }, line_set { path, set: { Key: value }, create: [lines] }, ini_set { path, section, set: { key: value } }, web_install { resolver, file_name },
 * workshop_download { app_id, ids: "12,34", to, layout: "vpk" | "folder", expect, note }.
 * Paths are relative to the install folder (forward slashes).
 */
export function buildInstallSteps(pack, values) {
	return (pack.install_step ?? [])
		.filter((s) => condOk(s, values))
		.map((s) => {
			if (s.type === "copy_if_missing") return { type: s.type, from: fill(s.from, values), to: fill(s.to, values), ...(s.guard ? { guard: fill(s.guard, values) } : {}) };
			if (s.type === "ini_set") {
				const set = {};
				for (const [k, v] of Object.entries(s.set ?? {})) set[k] = fill(v, values);
				return { type: s.type, path: fill(s.path, values), section: s.section, set, ...(s.create ? { create: true } : {}) };
			}
			if (s.type === "line_set") {
				const set = {};
				for (const [k, v] of Object.entries(s.set ?? {})) set[k] = fill(v, values);
				return { type: s.type, path: fill(s.path, values), set, ...(s.create ? { create: s.create.map((x) => fill(x, values)) } : {}) };
			}
			if (s.type === "workshop_download") {
				return { type: s.type, app_id: String(s.app_id), ids: String(values[s.ids] ?? ""), to: fill(s.to, values), layout: s.layout, expect: s.expect ?? [], note: s.note ?? "" };
			}
			return { type: s.type, resolver: s.resolver, file_name: s.file_name };
		});
}

// Game packs: declarative game definitions (TOML, schema v1) and the pure functions that turn one plus a server's
// settings into a launch (exe, cwd, argv, env) and its config files. No shell is involved anywhere: the launch is an
// argv array, so no value a person types can change what runs. See docs/game-packs/schema-v1.md.
import fs from "node:fs";
import path from "node:path";
import { parse as parseToml } from "smol-toml";

export const SCHEMA_VERSION = 1;
const OSES = ["windows", "linux"];
const FIELD_TYPES = ["text", "password", "int", "bool", "enum"];
// Names the panel supplies for every server, usable in templates without declaring a field.
const BUILTINS = ["name", "installDir", "steamCmdExe", "slug"];
const KEY_RE = /^[A-Za-z][A-Za-z0-9_]*$/;
const CONTROL_CHARS = /[\u0000-\u001f\u007f]/g;

export class PackError extends Error {
	constructor(file, problems) {
		super(`Game pack ${file}: ${problems.join("; ")}`);
		this.file = file;
		this.problems = problems;
	}
}

const isObj = (v) => v !== null && typeof v === "object" && !Array.isArray(v);

/** Placeholder names used in a template string. `{{` and `}}` are literal braces. */
function placeholdersOf(template) {
	const names = [];
	for (const m of template.replace(/\{\{|\}\}/g, "").matchAll(/\{([^{}]*)\}/g)) names.push(m[1]);
	return names;
}

function relPathProblem(p) {
	if (typeof p !== "string") return "must be a string";
	if (p === "") return null; // the install root itself
	if (/^([a-zA-Z]:|[\\/])/.test(p)) return "must be relative to the install folder";
	if (p.includes("\\")) return "must use forward slashes";
	if (p.split("/").includes("..")) return "must not contain ..";
	return null;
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
	}
	for (const p of Array.isArray(ports) ? ports : []) {
		if (!isObj(p) || !KEY_RE.test(p.key ?? "")) {
			bad.push("every port needs a key like queryPort");
			continue;
		}
		if (known.has(p.key)) bad.push(`duplicate or reserved key ${p.key}`);
		known.add(p.key);
		if (!Number.isInteger(p.default) || p.default < 1 || p.default > 65535) bad.push(`port ${p.key}: default must be 1 to 65535`);
		if (!["udp", "tcp"].includes(p.proto)) bad.push(`port ${p.key}: proto must be udp or tcp`);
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

	const checkTemplate = (where, text) => {
		if (typeof text !== "string") {
			bad.push(`${where} must be a string`);
			return;
		}
		for (const name of placeholdersOf(text)) if (!known.has(name)) bad.push(`${where} uses unknown value {${name}}`);
	};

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
				const cond = a?.when ?? a?.unless;
				if (!isObj(a) || (a.when !== undefined && a.unless !== undefined) || typeof cond !== "string" || !known.has(cond)) bad.push(`launch.args[${i}] must be a string or { when|unless, arg }`);
				for (const t of Array.isArray(a?.arg) ? a.arg : [a?.arg]) checkTemplate(`launch.args[${i}].arg`, t);
			}
		}
		for (const [i, c] of (launch.args_if ?? []).entries()) {
			const cond = c?.when ?? c?.unless;
			if (!isObj(c) || (c.when !== undefined && c.unless !== undefined) || typeof cond !== "string" || !known.has(cond)) bad.push(`launch.args_if[${i}] needs exactly one of when or unless, naming a key`);
			for (const a of Array.isArray(c?.arg) ? c.arg : [c?.arg]) checkTemplate(`launch.args_if[${i}].arg`, a);
		}
		for (const [k, v] of Object.entries(launch.env ?? {})) checkTemplate(`launch.env.${k}`, v);
	}

	for (const [i, c] of (pack.config_file ?? []).entries()) {
		const where = `config_file[${i}]`;
		const pp = relPathProblem(c?.path);
		if (pp || c.path === "") bad.push(`${where}.path ${pp ?? "is required"}`);
		if (c?.kind === "lines") {
			if (!Array.isArray(c.lines) || !c.lines.length) bad.push(`${where}.lines is required`);
			for (const [j, ln] of (Array.isArray(c.lines) ? c.lines : []).entries()) {
				checkTemplate(`${where}.lines[${j}]`, typeof ln === "string" ? ln : ln?.text);
				const cond = isObj(ln) ? (ln.when ?? ln.unless) : undefined;
				if (isObj(ln) && (cond === undefined ? false : !known.has(cond) || (ln.when !== undefined && ln.unless !== undefined))) bad.push(`${where}.lines[${j}] needs at most one of when or unless, naming a key`);
			}
		} else if (c?.kind === "ini") {
			if (typeof c?.section !== "string") bad.push(`${where}.section is required`);
			if (!isObj(c?.defaults)) bad.push(`${where}.defaults is required`);
			else for (const [k, v] of Object.entries(c.defaults)) if (typeof v !== "string") bad.push(`${where}.defaults.${k} must be a string`);
		} else bad.push(`${where}.kind must be ini or lines`);
	}
	for (const [i, b] of (pack.backup ?? []).entries()) {
		const pp = relPathProblem(b?.path);
		if (pp || b.path === "") bad.push(`backup[${i}].path ${pp ?? "is required"}`);
	}
	for (const [i, l] of (pack.log ?? []).entries()) {
		const pp = relPathProblem(l?.path);
		if (pp || l.path === "") bad.push(`log[${i}].path ${pp ?? "is required"}`);
		if (!["dir", "file"].includes(l?.kind)) bad.push(`log[${i}].kind must be dir or file`);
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
		default: {
			let trimmed = v === undefined || v === null ? "" : String(v).trim();
				if (f.strip) trimmed = trimmed.replace(new RegExp(f.strip, "g"), "").replace(/\s+/g, " ").trim();
			if (f.pattern && trimmed !== "" && !new RegExp(f.pattern).test(trimmed)) throw new Error(`${f.label ?? f.key} has a character or form this game's config cannot hold.`);
			if (f.max_len && trimmed.length > f.max_len) throw new Error(`${f.label ?? f.key} is longer than ${f.max_len} characters.`);
			let s = trimmed.replace(CONTROL_CHARS, "");
			if (s === "" && f.default_from) s = String(values[f.default_from] ?? "");
			if (s === "" && f.default !== undefined) s = String(f.default);
			if (s === "" && f.required) throw new Error(`${f.label ?? f.key} is required.`);
			return s;
		}
	}
}

/** The settings a launch is built from: declared fields and ports cleaned up per their rules, plus the panel's own values. */
export function resolveValues(pack, raw = {}) {
	const values = {};
	for (const k of BUILTINS) if (raw[k] !== undefined) values[k] = String(raw[k]).replace(CONTROL_CHARS, "");
	for (const p of pack.port ?? []) {
		const n = Number(raw[p.key]);
		values[p.key] = Number.isFinite(n) ? n : p.default;
	}
	for (const f of pack.field ?? []) values[f.key] = resolveField(f, raw, values);
	for (const d of pack.derive ?? []) values[d.key] = Number(values[d.from]) + d.add;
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
			out += String(values[template.slice(i + 1, end)] ?? "");
			i = end;
		} else out += c;
	}
	return out;
}

/** The launch for one OS: { exe, cwd, args, env }, with exe and cwd relative to the install folder (forward slashes). */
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
		else if (t.when !== undefined ? truthy(values[t.when]) : !truthy(values[t.unless])) for (const a of Array.isArray(t.arg) ? t.arg : [t.arg]) args.push(fill(a, values));
	}
	for (const c of conditional) if (c.when !== undefined ? truthy(values[c.when]) : !truthy(values[c.unless])) for (const a of Array.isArray(c.arg) ? c.arg : [c.arg]) args.push(fill(a, values));
	const env = {};
	for (const [k, v] of Object.entries({ ...(l.env ?? {}), ...(o.env ?? {}) })) env[k] = fill(v, values);
	return { exe, cwd: l.cwd ?? "", args, env };
}

/** The config files to write when a server is created: [{ path, content }], path relative to the install folder. */
export function buildConfigFiles(pack, values) {
	return (pack.config_file ?? []).map((c) => {
		const eol = c.eol === "lf" ? "\n" : "\r\n";
		const on = (ln) => (ln.when !== undefined ? truthy(values[ln.when]) : ln.unless === undefined || !truthy(values[ln.unless]));
		const lines =
			c.kind === "lines"
				? [...c.lines.filter((ln) => typeof ln === "string" || on(ln)).map((ln) => fill(typeof ln === "string" ? ln : ln.text, values)), ""]
				: [`[${c.section}]`, ...Object.entries(c.defaults).map(([k, v]) => `${k}=${fill(v, values)}`), ""];
		return { path: c.path, content: lines.join(eol) };
	});
}

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { buildInstallSteps, buildLaunch, buildStop, buildWarnings, loadAllPacks, resolveValues } from "./packs.js";
import { runInstallSteps } from "./packInstall.js";
import { mojangServerJar, terrariaServerZip } from "../services/webResolvers.js";
import { implicitPortsOf } from "../data/portRules.js";

// Packs ship in the repo's games/ folder (inside app.asar when packaged; plain fs reads work there).
const GAMES_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..", "..", "games");

let cache = null;

/** The pack for a game id, or null when the game is still on its JS definition. Loaded once. */
export function getPack(id) {
	cache ??= loadAllPacks(GAMES_DIR);
	return cache.get(id) ?? null;
}

/** Every pack, by id (loaded once). */
export function loadAllPacksCached() {
	cache ??= loadAllPacks(GAMES_DIR);
	return cache;
}

/** For tests: drop the loaded packs. */
export function resetPackCache() {
	cache = null;
}

/**
 * One argument quoted so Windows' CommandLineToArgvW reads back exactly the same string. A `-Key=value` argument
 * quotes only the value (`-Key="a b"`): Unreal and Source games search the raw command line for `-Key=` and would
 * cut the value at the first space if the quote came before the dash.
 */
export function quoteArg(arg) {
	const s = String(arg);
	const keyed = /^(--?[A-Za-z][A-Za-z0-9_.]*=)([\s\S]*)$/.exec(s);
	if (keyed) return keyed[1] + quoteValue(keyed[2]);
	return quoteValue(s);
}

function quoteValue(s) {
	if (s !== "" && !/[\s"]/.test(s)) return s;
	let out = '"';
	let slashes = 0;
	for (const ch of s) {
		if (ch === "\\") {
			slashes += 1;
		} else if (ch === '"') {
			out += "\\".repeat(slashes * 2 + 1) + '"';
			slashes = 0;
		} else {
			out += "\\".repeat(slashes) + ch;
			slashes = 0;
		}
	}
	return `${out}${"\\".repeat(slashes * 2)}"`;
}

export function quoteArgv(argv) {
	return argv.map(quoteArg).join(" ");
}

/** A command name with no folder and no extension (`java`): looked up on PATH, not inside the install folder. */
const bareCommand = (exe) => !exe.includes("/") && !/\.[A-Za-z0-9]+$/.test(exe);

/** The full path of `name` on this machine's PATH, or null (also null when `os` is not the OS running the panel). */
function onPath(name, os) {
	if ((os === "windows") !== (process.platform === "win32")) return null;
	const exts = os === "windows" ? [".exe", ".cmd", ".bat"] : [""];
	for (const dir of (process.env.PATH ?? "").split(path.delimiter)) {
		if (!dir) continue;
		for (const ext of exts) {
			const p = path.join(dir, name + ext);
			try {
				if (fs.statSync(p).isFile()) return p;
			} catch {}
		}
	}
	return null;
}

/** `rel` (forward slashes) under `root`. */
const underRoot =(root, rel) => (rel ? path.join(root, ...rel.split("/")) : root);

/**
 * Everything the panel needs to run a pack game, from the settings the person typed.
 * `launch` has the shape the panel already stores (exe, args as one command-line string, cwd, env) plus `argv`.
 * `secretsPending` lists generate-fields that are still empty: their value would differ from whatever else was
 * written from the same settings, so the caller should fall back until it passes them in.
 */
export function planPack(pack, params, { installRoot, os = process.platform === "win32" ? "windows" : "linux" }) {
	const values = resolveValues(pack, params);
	const l = buildLaunch(pack, values, os);
	const cwd = underRoot(installRoot, l.cwd);
	// In a pack, `exe` is relative to `cwd` (as the old defs and the parity test treat it), not to the install folder.
	const launch = {
		exe: bareCommand(l.exe) ? (onPath(l.exe, os) ?? l.exe) : path.join(cwd, ...l.exe.split("/")),
		args: quoteArgv(l.args),
		argv: l.args,
		cwd,
	};
	if (Object.keys(l.env).length) launch.env = l.env;
	const secretsPending = (pack.field ?? []).filter((f) => f.generate && !String(params[f.key] ?? "").trim()).map((f) => f.key);
	return { values, launch, stop: buildStop(pack, values), steps: buildInstallSteps(pack, values), warnings: buildWarnings(pack, values), secretsPending };
}

const RESOLVERS = { mojangServerJar, terrariaServerZip };

/**
 * The template-shaped `webInstall` for a pack's [install.web] (what data/gameTemplates.js carries for a JS definition), or null.
 * The resolver is looked up by name; its hosts are the only places the panel may download from.
 */
export function webInstallFromPack(pack) {
	const w = pack?.install?.web;
	if (!w) return null;
	const make = RESOLVERS[w.resolver];
	const slash = (p) => p.split("/").join("\\");
	const out = {
		label: w.label,
		hosts: make.hosts,
		kind: w.kind,
		...(w.kind === "file" ? { fileName: w.file_name } : {}),
		...(w.expect ? { expect: w.expect.map(slash) } : {}),
		resolve: make(w.version),
	};
	if (w.extra?.length) {
		out.extras = w.extra.map((x) => ({
			label: x.label,
			why: x.why,
			hosts: x.hosts,
			url: x.url,
			kind: x.kind,
			bytes: x.bytes,
			sha256: x.sha256,
			signer: x.signer,
			pick: new RegExp(x.pick, "i"),
			expect: x.expect,
			into: slash(x.into),
		}));
	}
	return out;
}

/** Run the pack's install steps inside `installRoot`. */
export function applyInstallSteps(plan, installRoot, log, extra = {}) {
	return runInstallSteps(plan.steps, installRoot, { log, ...extra });
}

/**
 * What GET /templates lists for a pack game: the same shape the JS definitions give (see serverCreationService.listTemplates).
 * Needs the pack's [ui] table; returns null for a pack without one.
 */
export function listingFromPack(pack) {
	const ui = pack?.ui;
	if (!ui) return null;
	const ports = (pack.port ?? []).map((p) => ({ key: p.key, label: p.label, default: p.default }));
	const web = webInstallFromPack(pack);
	return {
		id: pack.game.id,
		displayName: pack.game.name,
		type: pack.game.type,
		sharedInstall: Boolean(pack.install?.shared),
		fields: ui.fields,
		ports,
		implicitPorts: ports.some((p) => p.key === "port") ? implicitPortsOf({ implicitPorts: pack.implicit_port ?? [] }) : [],
		mapChoices: ui.map_choices ?? null,
		fieldMeta: ui.field_meta ?? null,
		requiresEula: Boolean(pack.game.requires_eula),
		sessionIsAddress: Boolean(ui.session_is_address),
		zipInstall: null,
		webInstall: web ? { label: web.label, hosts: web.hosts } : null,
	};
}

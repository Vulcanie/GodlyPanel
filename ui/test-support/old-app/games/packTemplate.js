import { buildConfigFiles, buildEntryFields, buildLaunch, buildStop, buildWarnings, resolveValues } from "./packs.js";
import { platform } from "../platform/index.js";
import { getPack, quoteArg, quoteArgv, webInstallFromPack } from "./packRuntime.js";
import { loadAllPacksCached } from "./packRuntime.js";

/**
 * Turns a game pack into the shape the panel's creation flow, backup, log and mod code reads: `{ template, backup, logs, launchOptions, mods }`.
 * This is what the old `src/server/data/games/<id>.js` files exported, built from `games/<id>.toml` instead.
 * Paths in `backup`, `logs` and the config files are relative to the install folder plus `[install] layout_root`;
 * `[entry]` paths are relative to the install folder itself.
 */

// Server file paths use the host's own separator (installDir, scripts and config files are what the OS opens).
const sep = () => (platform.id === "linux" ? "/" : "\\");
const back = (rel) => rel.split("/").join(sep());
const WINDOW_TITLE = /["%&|<>^!\u0000-\u001f]/g;
const windowTitle = (name, fallback) => String(name ?? "").replace(WINDOW_TITLE, "").trim() || fallback;

/** One argument for a .bat line: like quoteArg, plus quotes around a value that holds cmd's own operators. */
function batArg(arg) {
	const s = String(arg);
	if (/[&|<>^]/.test(s) && !/["\s]/.test(s)) {
		const keyed = /^(--?[A-Za-z][A-Za-z0-9_.]*=)([\s\S]*)$/.exec(s);
		return keyed ? `${keyed[1]}"${keyed[2]}"` : `"${s}"`;
	}
	return quoteArg(s);
}

const join = (root, rel) => (rel ? `${root}${sep()}${back(rel)}` : root);
const underLayout = (layout, rel) => (layout ? `${layout}/${rel}` : rel);

/** The process name the panel watches: [game] process_name, else the launched program's own file name. */
function exeName(pack, values) {
	return buildLaunch(pack, values, platform.id).exe.split("/").pop();
}

function processNameOf(pack, values) {
	const name = pack.game.process_name ?? exeName(pack, values);
	return platform.id === "linux" ? name.replace(/.exe$/i, "") : name;
}

function optional(obj) {
	for (const k of Object.keys(obj)) if (obj[k] === undefined) delete obj[k];
	return obj;
}

export function templateFromPack(pack) {
	const g = pack.game;
	const inst = pack.install ?? {};
	const ui = pack.ui ?? {};
	const entryDef = pack.entry;
	const layout = inst.layout_root ?? "";
	const ports = (pack.port ?? []).map((p) => ({ key: p.key, label: p.label, default: p.default }));
	const fieldKeys = (pack.field ?? []).map((f) => f.key);

	const template = optional({
		id: g.id,
		displayName: g.name,
		type: g.type,
		method: g.method,
		description: g.description,
		updateAppId: inst.steam_app_id,
		storeAppId: inst.store_app_id,
		updateBranch: inst.branch,
		updateMod: inst.update_mod,
		estimatedInstallBytes: inst.estimated_bytes,
		sharedInstall: Boolean(inst.shared),
		installLayoutRoot: back(layout),
		fields: ui.fields ?? [],
		fieldMeta: ui.field_meta,
		ports,
		implicitPorts: pack.implicit_port,
		mapChoices: ui.map_choices,
		sessionIsAddress: ui.session_is_address ? true : undefined,
		requiresEula: g.requires_eula ? true : undefined,
		webInstall: webInstallFromPack(pack) ?? undefined,
	});

	// The settings the person typed, cleaned by the pack's own field rules (throws on a value the pack refuses).
	// Only the field keys come back, generated secrets included, so the launch planned later sees the same values.
	template.resolveParams = (raw) => {
		const values = resolveValues(pack, raw);
		const out = {};
		for (const key of fieldKeys) if (key in values) out[key] = values[key];
		return out;
	};

	template.buildStartScriptFilename = () => {
		const name = entryDef?.start_script ?? "Start_Server.bat";
		return platform.id === "linux" ? name.replace(/\.bat$/i, ".sh") : name;
	};

	// The hand-launch fallback: the same command the panel starts directly, as a .bat. The panel does not run it.
	template.buildStartScript = (p) => {
		const l = buildLaunch(pack, resolveValues(pack, p), platform.id);
		if (platform.id === "linux") {
			const q = (s) => `'${String(s).replace(/'/g, `'\\''`)}'`;
			return [
				"#!/bin/sh",
				`cd "$(dirname "$0")"${l.cwd ? ` && cd ${q(l.cwd)}` : ""}`,
				...Object.entries(l.env ?? {}).map(([k, v]) => `export ${k}=${q(v)}`),
				`exec ${[l.exe, ...l.args].map(q).join(" ")}`,
				"",
			].join("\n");
		}
		const exe = back(l.exe);
		const args = l.args.map(batArg).join(" ").replace(/%/g, "%%");
		return [
			"@echo off",
			`cd /d "%~dp0${l.cwd ? back(l.cwd) : ""}"`,
			...Object.entries(l.env ?? {}).map(([k, v]) => `set "${k}=${String(v).replace(/"/g, "").replace(/%/g, "%%")}"`),
			`start /MIN "${windowTitle(p.name, g.name)}" ${exe}${args ? ` ${args}` : ""}`,
			"",
		].join("\r\n");
	};

	// Every config file of the pack. They are written after the install folder is in place, relative to the install folder itself.
	if (pack.config_file?.length) {
		template.buildExtraFiles = (p) =>
			buildConfigFiles(pack, resolveValues(pack, p)).map((f) => ({ relPath: back(underLayout(layout, f.path)), content: f.content }));
	}

	// Notices shown after the files are written (the install steps add their own).
	if (pack.warning?.length) {
		template.postWrite = async (p) => ({ warnings: buildWarnings(pack, resolveValues(pack, p)) });
	}

	template.buildServerEntry = (p) => {
		const values = resolveValues(pack, p);
		const e = buildEntryFields(pack, values) ?? {};
		const entry = {
			name: p.name,
			type: g.type,
			method: g.method,
			host: "127.0.0.1",
			port: p.port,
		};
		if (e.queryPort) entry.queryPort = p.queryPort;
		if (e.sessionName !== undefined) entry.sessionName = e.sessionName || p.name;
		if (e.serverPassword) entry.serverPassword = p.serverPassword;
		if (e.configPath) entry.configPath = join(p.installDir, e.configPath);
		if (e.configPaths) entry.configPaths = Object.fromEntries(Object.entries(e.configPaths).map(([k, v]) => [k, join(p.installDir, v)]));
		Object.assign(entry, {
			startScriptPath: join(p.installDir, underLayout(layout, p.startScriptFilename)),
			workingDir: join(p.installDir, e.workingDir),
			processName: processNameOf(pack, values),
			steamCmdPath: p.steamCmdExe,
			installDir: `${p.installDir}${sep()}`,
			updateAppId: inst.steam_app_id,
			autoUpdate: false,
		});
		if (g.window_mode) entry.windowMode = g.window_mode;
		if (inst.branch) entry.updateBranch = inst.branch;
		if (inst.update_mod) entry.updateMod = inst.update_mod;
		Object.assign(entry, buildStop(pack, values) ?? {});
		Object.assign(entry, e.extra ?? {});
		return optional(entry);
	};

	return template;
}

export function backupFromPack(pack) {
	const layout = pack.install?.layout_root ?? "";
	const paths = (pack.backup ?? []).map((b) => {
		if (b.from_property) {
			return optional({
				base: "property",
				file: underLayout(layout, b.from_property.file),
				key: b.from_property.key,
				default: b.from_property.default,
				suffix: b.from_property.suffix,
				label: b.label,
				exclude: b.exclude,
			});
		}
		return optional({ base: "install", rel: underLayout(layout, b.path), label: b.label, exclude: b.exclude });
	});
	return paths.length ? { paths } : undefined;
}

export function logsFromPack(pack) {
	const layout = pack.install?.layout_root ?? "";
	const logs = (pack.log ?? []).map((l) => ({ kind: l.kind, base: "install", rel: underLayout(layout, l.path), label: l.label }));
	return logs.length ? logs : undefined;
}

export function moduleFromPack(pack) {
	return optional({
		template: templateFromPack(pack),
		backup: backupFromPack(pack),
		logs: logsFromPack(pack),
		launchOptions: pack.game.launch_options === "true" ? true : undefined,
		mods: pack.mods,
	});
}

let modules = null;

/** The pack games the panel offers (hidden packs stay loadable but are not registered), in id order. */
export function packModules() {
	if (!modules) {
		modules = [...loadAllPacksCached().values()]
			.filter((p) => !p.game.hidden)
			.sort((a, b) => (a.game.id < b.game.id ? -1 : 1))
			.map(moduleFromPack);
	}
	return modules;
}

export function packModuleFor(id) {
	const p = getPack(id);
	return p ? moduleFromPack(p) : null;
}

// quoteArgv is re-exported for the .bat fallback tests.
export { quoteArgv };

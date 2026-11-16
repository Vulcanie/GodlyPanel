import { execFile } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

// Runs the install steps a pack resolves to (see buildInstallSteps in packs.js) against a game's install folder.
// Every path is relative to installRoot and must stay inside it.

function insideRoot(installRoot, rel) {
	if (typeof rel !== "string" || !rel) throw new Error("Install step path must be a non-empty string.");
	const root = path.resolve(installRoot);
	const full = path.resolve(root, rel);
	if (full !== root && !full.startsWith(root + path.sep)) {
		throw new Error(`Install step path "${rel}" is outside the install folder.`);
	}
	return full;
}

async function copyIfMissing(step, installRoot, emit) {
	const from = insideRoot(installRoot, step.from);
	const to = insideRoot(installRoot, step.to);
	// `guard` (optional) is the path whose absence triggers the copy; it defaults to the destination.
	const guard = step.guard ? insideRoot(installRoot, step.guard) : to;
	if (fs.existsSync(guard)) return;
	let stat;
	try {
		stat = await fs.promises.stat(from);
	} catch (e) {
		emit(`(Couldn't copy ${step.from}: ${e.code === "ENOENT" ? "it isn't there" : e.message}. The game uses its built-in copy.)`);
		return;
	}
	try {
		if (stat.isDirectory()) {
			await fs.promises.cp(from, to, { recursive: true, force: false, errorOnExist: false });
		} else {
			await fs.promises.mkdir(path.dirname(to), { recursive: true });
			await fs.promises.copyFile(from, to);
		}
		emit(`Copied ${step.from} to ${step.to}`);
	} catch (e) {
		emit(`(Couldn't copy ${step.from}: ${e.message}. The game uses its built-in copy.)`);
	}
}

// Finds `[section]` (case-insensitive). `start`..`end` is the range of lines that belong to it.
function findSection(lines, section) {
	const want = section.trim().toLowerCase();
	for (let i = 0; i < lines.length; i++) {
		const m = /^\[(.*)\]$/.exec(lines[i].trim());
		if (m && m[1].trim().toLowerCase() === want) {
			let end = i + 1;
			while (end < lines.length && !/^\[.*\]$/.test(lines[end].trim())) end++;
			return { header: i, start: i + 1, end };
		}
	}
	return null;
}

// Changes one key in place. `cr` is "\r" for a CRLF file, "" for LF, so new and changed lines match the file.
function setKey(lines, section, key, value, cr) {
	const sec = findSection(lines, section);
	const want = key.trim().toLowerCase();
	if (sec) {
		for (let i = sec.start; i < sec.end; i++) {
			const t = lines[i].trim();
			if (t === "" || t[0] === ";" || t[0] === "#") continue;
			const eq = t.indexOf("=");
			if (eq < 0) continue;
			const fileKey = t.slice(0, eq).trim();
			if (fileKey.toLowerCase() === want) {
				lines[i] = `${fileKey}=${value}${cr}`;
				return;
			}
		}
		let last = sec.start - 1;
		for (let i = sec.start; i < sec.end; i++) if (lines[i].trim() !== "") last = i;
		lines.splice(last + 1, 0, `${key}=${value}${cr}`);
		return;
	}
	if (lines.length && lines[lines.length - 1].trim() !== "") lines.push(cr);
	lines.push(`[${section}]${cr}`);
	lines.push(`${key}=${value}${cr}`);
}

async function iniSet(step, installRoot, emit) {
	const file = insideRoot(installRoot, step.path);
	let text;
	try {
		text = await fs.promises.readFile(file, "utf8");
	} catch (e) {
		if (e.code === "ENOENT" && step.create) {
			text = "";
			await fs.promises.mkdir(path.dirname(file), { recursive: true });
		} else if (e.code === "ENOENT") {
			emit(`(${step.path} isn't there yet, skipping its settings.)`);
			return;
		} else {
			throw e;
		}
	}
	const cr = text.includes("\r\n") ? "\r" : "";
	const hadTrailing = text === "" || text.endsWith("\n");
	const body = hadTrailing && text !== "" ? text.slice(0, -1) : text;
	const lines = text === "" ? [] : body.split("\n");
	for (const [key, value] of Object.entries(step.set ?? {})) {
		setKey(lines, step.section, key, String(value), cr);
	}
	const out = lines.join("\n") + (hadTrailing && lines.length ? "\n" : "");
	if (out === text) return;
	await fs.promises.writeFile(file, out, "utf8");
	emit(`Updated ${step.path} [${step.section}].`);
}

/**
 * Sets `Key=value` in a file with no sections (the line that starts with `Key=` is replaced; a missing key is added at the end).
 * A missing file is made from `create` (a list of lines) when the step has one, else skipped.
 */
async function lineSet(step, installRoot, emit) {
	const CRLF = String.fromCharCode(13, 10);
	const LF = String.fromCharCode(10);
	const file = insideRoot(installRoot, step.path);
	let text;
	try {
		text = await fs.promises.readFile(file, "utf8");
	} catch (e) {
		if (e.code !== "ENOENT") throw e;
		if (!step.create) {
			emit(`(${step.path} isn't there yet, skipping its settings.)`);
			return;
		}
		await fs.promises.mkdir(path.dirname(file), { recursive: true });
		await fs.promises.writeFile(file, [...step.create, ""].join(CRLF), "utf8");
		emit(`Made ${step.path}.`);
		return;
	}
	const eol = text.includes(CRLF) ? CRLF : LF;
	let out = text;
	for (const [key, value] of Object.entries(step.set ?? {})) {
		// Keys are plain names (letters, digits, `_`, `.`), so a dot is the only character to neutralise.
		const line = new RegExp(`^${key.split(".").join("[.]")}=.*`, "m");
		if (line.test(out)) out = out.replace(line, () => `${key}=${value}`);
		else out = `${out}${out === "" || out.endsWith(LF) ? "" : eol}${key}=${value}${eol}`;
	}
	if (out === text) return;
	await fs.promises.writeFile(file, out, "utf8");
	emit(`Updated ${step.path}.`);
}

// ---- workshop_download ----------------------------------------------------------------------------------------------------------------

/** The first bytes of a Source package (.vpk); a legacy Workshop item's .bin starts with them too. */
const VPK_MAGIC = Buffer.from([0x34, 0x12, 0xaa, 0x55]);

function runSteamCmd(steamCmdExe, args, timeoutMs) {
	return new Promise((resolve) => {
		execFile(steamCmdExe, args, { windowsHide: true, timeout: timeoutMs, maxBuffer: 32 * 1024 * 1024 }, (error, stdout) => {
			// SteamCMD's exit code is not reliable (non-zero after a self-update); the files it left are what count.
			resolve({ output: String(stdout ?? ""), error });
		});
	});
}

async function filesUnder(dir, depth = 4) {
	const found = [];
	for (const entry of await fs.promises.readdir(dir, { withFileTypes: true }).catch(() => [])) {
		const full = path.join(dir, entry.name);
		if (entry.isDirectory() && depth > 0) found.push(...(await filesUnder(full, depth - 1)));
		else if (entry.isFile()) found.push(full);
	}
	return found.sort();
}

async function isVpk(file) {
	const handle = await fs.promises.open(file, "r").catch(() => null);
	if (!handle) return false;
	try {
		const head = Buffer.alloc(4);
		const { bytesRead } = await handle.read(head, 0, 4, 0);
		return bytesRead === 4 && head.equals(VPK_MAGIC);
	} finally {
		await handle.close();
	}
}

function whyItFailed(output, id) {
	const lines = String(output ?? "").split(/\r?\n/).reverse();
	const line = lines.find((l) => l.includes(id) && /error|fail|denied|timeout|no subscription/i.test(l));
	return line ? ` (${line.trim().slice(0, 160)})` : "";
}

function matchesExpect(entries, expect) {
	if (!expect.length) return true;
	return entries.some((e) => {
		const name = e.name.toLowerCase();
		return expect.some((want) => (want.startsWith("*") ? name.endsWith(want.slice(1).toLowerCase()) : name === want.toLowerCase()));
	});
}

/**
 * Downloads Steam Workshop items with SteamCMD (anonymous login). An item that cannot be fetched is a warning, never fatal.
 *  layout "vpk": all items go to a scratch folder in one call; each item's package files (.vpk or .bin starting with the
 *    VPK magic) are copied to `to/<id>.vpk` (`<id>_2.vpk` for a further one).
 *  layout "folder": one call per item into the install folder; the item's folder is moved to `to/<id>`, and `expect`
 *    (names, or `*.ext`) is checked at its top level, because a mod one folder too deep is not loaded.
 */
async function workshopDownload(step, installRoot, emit, ctx) {
	const ids = String(step.ids ?? "").split(",").map((s) => s.trim()).filter(Boolean);
	if (ids.length === 0) return;
	if (!ctx.steamCmdExe) {
		ctx.warn("Workshop items were not downloaded: SteamCMD's location is not known.");
		return;
	}
	const run = ctx.runSteamCmd ?? runSteamCmd;
	const dest = insideRoot(installRoot, step.to);
	const done = [];
	if (step.layout === "vpk") {
		const scratch = await fs.promises.mkdtemp(path.join(os.tmpdir(), "gp-workshop-"));
		try {
			const args = ["+force_install_dir", scratch, "+login", "anonymous"];
			for (const id of ids) args.push("+workshop_download_item", step.app_id, id);
			args.push("+quit");
			emit(`Downloading ${ids.length} Workshop item(s) with SteamCMD...`);
			const { output } = await run(ctx.steamCmdExe, args, 30 * 60_000);
			await fs.promises.mkdir(dest, { recursive: true });
			for (const id of ids) {
				const files = await filesUnder(path.join(scratch, "steamapps", "workshop", "content", step.app_id, id));
				const packages = [];
				for (const file of files) if (/\.(vpk|bin)$/i.test(file) && (await isVpk(file))) packages.push(file);
				if (packages.length === 0) {
					ctx.warn(`Workshop item ${id} was not added: Steam gave no addon file for it${whyItFailed(output, id)}. Check the number is an addon (not a collection) and that it is public.`);
					continue;
				}
				for (const [i, file] of packages.entries()) {
					const name = i === 0 ? `${id}.vpk` : `${id}_${i + 1}.vpk`;
					await fs.promises.copyFile(file, path.join(dest, name));
					done.push(name);
					emit(`Added ${name} to ${step.to}.`);
				}
			}
		} finally {
			await fs.promises.rm(scratch, { recursive: true, force: true }).catch(() => {});
		}
	} else {
		const root = path.resolve(installRoot);
		const content = path.join(root, "steamapps", "workshop", "content", step.app_id);
		try {
			await fs.promises.mkdir(dest, { recursive: true });
			for (const id of ids) {
				emit(`Downloading Workshop item ${id} with SteamCMD (this can take a long time for a big one)...`);
				const args = ["+force_install_dir", root, "+login", "anonymous", "+workshop_download_item", step.app_id, id, "+quit"];
				const { output } = await run(ctx.steamCmdExe, args, 90 * 60_000);
				const from = path.join(content, id);
				const found = await fs.promises.readdir(from).catch(() => []);
				if (found.length === 0) {
					ctx.warn(`Workshop item ${id} was not added: Steam gave no files for it${whyItFailed(output, id)}. Check the number is the item's own page (not a collection) and that it is public.`);
					continue;
				}
				const to = path.join(dest, id);
				await fs.promises.rm(to, { recursive: true, force: true });
				try {
					await fs.promises.rename(from, to);
				} catch {
					await fs.promises.cp(from, to, { recursive: true });
				}
				done.push(id);
				emit(`Added item ${id} to ${step.to}.`);
				const top = await fs.promises.readdir(to, { withFileTypes: true }).catch(() => []);
				if (!matchesExpect(top, step.expect ?? [])) {
					ctx.warn(`Item ${id} was put in ${step.to}/${id}, but its top level has none of: ${step.expect.join(", ")}. The game will not load an item that sits one folder too deep, so open that folder and check.`);
				}
			}
		} finally {
			// Only items were downloaded here; SteamCMD's bookkeeping for them is no use once they are moved.
			await fs.promises.rm(path.join(root, "steamapps", "workshop"), { recursive: true, force: true }).catch(() => {});
		}
	}
	if (done.length > 0 && step.note) ctx.warn(step.note);
}

/**
 * Runs resolved install steps in order. Returns the log lines (also passed to `log` as they happen).
 * Throws on a path that leaves installRoot or an unknown step type; a missing or uncopyable source is logged and skipped.
 * Options: `log`; `steamCmdExe` (for workshop_download); `warn(text)` receives notes the person should see with the finished
 * server (a Workshop item that could not be fetched); `runSteamCmd(exe, args, timeoutMs)` replaces SteamCMD in tests.
 */
export async function runInstallSteps(steps, installRoot, { log = () => {}, steamCmdExe, warn = () => {}, runSteamCmd: runner } = {}) {
	const out = [];
	const emit = (line) => {
		out.push(line);
		log(line);
	};
	const ctx = { steamCmdExe, warn, runSteamCmd: runner };
	for (const step of steps ?? []) {
		if (step.type === "copy_if_missing") await copyIfMissing(step, installRoot, emit);
		else if (step.type === "line_set") await lineSet(step, installRoot, emit);
		else if (step.type === "ini_set") await iniSet(step, installRoot, emit);
		else if (step.type === "workshop_download") await workshopDownload(step, installRoot, emit, ctx);
		else if (step.type === "web_install") emit("(web_install is not run by this step runner yet.)");
		else throw new Error(`Unknown install step type: ${step.type}`);
	}
	return out;
}

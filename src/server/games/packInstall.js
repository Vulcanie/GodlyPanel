import fs from "node:fs";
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
		if (e.code === "ENOENT") {
			emit(`(${step.path} isn't there yet, skipping its settings.)`);
			return;
		}
		throw e;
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
 * Runs resolved install steps in order. Returns the log lines (also passed to `log` as they happen).
 * Throws on a path that leaves installRoot or an unknown step type; a missing or uncopyable source is logged and skipped.
 */
export async function runInstallSteps(steps, installRoot, { log = () => {} } = {}) {
	const out = [];
	const emit = (line) => {
		out.push(line);
		log(line);
	};
	for (const step of steps ?? []) {
		if (step.type === "copy_if_missing") await copyIfMissing(step, installRoot, emit);
		else if (step.type === "ini_set") await iniSet(step, installRoot, emit);
		else if (step.type === "web_install") emit("(web_install is not run by this step runner yet.)");
		else throw new Error(`Unknown install step type: ${step.type}`);
	}
	return out;
}

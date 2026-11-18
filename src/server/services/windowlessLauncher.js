import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { paths } from "../paths.js";
import { readJson, writeJsonAtomic, createWriteQueue } from "../util/atomicJson.js";
import { sameImage } from "./processCheck.js";
import { platform } from "../platform/index.js";
import { cmdSafe } from "../platform/win32.js";
import { client as engine, rustOwned } from "./processClient.js";

export { cmdSafe };

// "No window" mode: the panel starts the game program itself instead of going
// through the server's start script. That script's `start /MIN game.exe` is
// what opens a console on the taskbar; here there is no shell, no `start`, and
// the process gets CREATE_NO_WINDOW, so there is nothing to show.
//
// A side benefit: with no window to read, the program's output goes to a log
// file the panel can show, and the panel knows the process id exactly.

const PID_FILE = path.join(paths.dataDir, "state", "server-pids.json");
const enqueue = createWriteQueue();
const MAX_LOG_BYTES = 5 * 1024 * 1024;
const EARLY_EXIT_WINDOW_MS = 3000;

const PRIORITIES = {
	low: os.constants.priority.PRIORITY_LOW,
	belowNormal: os.constants.priority.PRIORITY_BELOW_NORMAL,
	normal: os.constants.priority.PRIORITY_NORMAL,
	aboveNormal: os.constants.priority.PRIORITY_ABOVE_NORMAL,
	high: os.constants.priority.PRIORITY_HIGH,
	realtime: os.constants.priority.PRIORITY_HIGHEST,
};

const safeName = (name) => String(name).replace(/[^a-z0-9._-]+/gi, "_").slice(0, 80) || "server";

export function serverLogPath(server) {
	return path.join(paths.serverLogsDir, `${safeName(server.name)}.log`);
}

// ---- process id registry -------------------------------------------------

async function readPids() {
	return (await readJson(PID_FILE, {})) ?? {};
}

function recordPid(name, pid, exe) {
	return enqueue(async () => {
		const all = await readPids();
		all[name] = { pid, exe: path.basename(exe), at: Date.now() };
		await writeJsonAtomic(PID_FILE, all);
	});
}

export function forgetPid(name) {
	// The daemon owns the pid file then: writing it from here too would race its own writes.
	if (rustOwned()) return engine.forget(name).then(() => {}, () => {});
	return enqueue(async () => {
		const all = await readPids();
		if (!(name in all)) return;
		delete all[name];
		await writeJsonAtomic(PID_FILE, all);
	});
}

/** Does this process id still belong to the program we started? (Ids get reused.) */
async function pidIsStill(pid, imageName) {
	// The whole image name is compared (see sameImage); cutting it to 25 characters never matched a long Unreal name.
	const name = await platform.imageNameOf(pid);
	return Boolean(name) && sameImage(name, imageName);
}

/** The live process id of a server the panel launched itself, or null. */
export async function getRecordedPid(server) {
	const entry = (await readPids())[server.name];
	if (!entry) return null;
	return (await pidIsStill(entry.pid, entry.exe)) ? entry.pid : null;
}

// ---- launching -----------------------------------------------------------

function rotateIfLarge(file) {
	try {
		if (fs.statSync(file).size > MAX_LOG_BYTES) fs.renameSync(file, `${file}.1`);
	} catch {
		// No log yet.
	}
}

function tailOf(file, bytes = 1500) {
	try {
		const size = fs.statSync(file).size;
		const fd = fs.openSync(file, "r");
		const buf = Buffer.alloc(Math.min(bytes, size));
		fs.readSync(fd, buf, 0, buf.length, Math.max(0, size - buf.length));
		fs.closeSync(fd);
		return buf.toString("utf8").trim();
	} catch {
		return "";
	}
}

export function launchProblem(launch) {
	if (!launch || typeof launch.exe !== "string") return "No program has been set for this server.";
	if (!fs.existsSync(launch.exe)) return `The program "${launch.exe}" doesn't exist.`;
	if (launch.cwd && !fs.existsSync(launch.cwd)) return `The folder "${launch.cwd}" doesn't exist.`;
	return null;
}

/**
 * Start `server.launch` with no window. Resolves once it's running (or has
 * clearly failed); the process is left running on its own after this returns.
 */
export async function launchWindowless(server) {
	// A Linux server saved with only a start script (no pack launch) runs that script with the shell.
	const launch = server.launch ?? (platform.id === "linux" && server.startScriptPath ? { exe: platform.shellExe, argv: [server.startScriptPath], cwd: server.workingDir || path.dirname(server.startScriptPath) } : null);
	const problem = launchProblem(launch);
	if (problem) throw new Error(problem);

	writeScriptFiles(launch);

	fs.mkdirSync(paths.serverLogsDir, { recursive: true });
	const logFile = serverLogPath(server);
	rotateIfLarge(logFile);
	let fd = fs.openSync(logFile, "a");
	fs.writeSync(fd, `\n--- started ${new Date().toISOString()} ---\n`);

	const cwd = launch.cwd || path.dirname(launch.exe);
	const env = { ...process.env, ...(launch.env ?? {}) };

	let child;
	let viaCmd = false;
	try {
		// The platform decides how: a hidden cmd on Windows (so a console program gets a console with no window), a detached
		// process group on Linux.
		({ child, viaCmd } = platform.spawnServer({
			launch,
			logFile,
			fd,
			cwd,
			env,
			closeFd: () => {
				fs.closeSync(fd);
				fd = -1;
			},
		}));
	} finally {
		// The child has its own copy of the handle.
		if (fd >= 0) fs.closeSync(fd);
	}

	await new Promise((resolve, reject) => {
		child.once("error", reject);
		child.once("spawn", resolve);
	});
	child.unref();

	// The program itself is a child of the cmd that was started; find it once it's up.
	const found = viaCmd ? platform.findChildPid(child.pid, path.basename(launch.exe)) : Promise.resolve(child.pid);

	// A program that dies straight away has almost always been given bad
	// arguments or is missing a file — say so rather than reporting a launch.
	let exitCode = null;
	child.once("exit", (code) => {
		exitCode = code ?? -1;
	});
	await new Promise((resolve) => setTimeout(resolve, EARLY_EXIT_WINDOW_MS));
	if (exitCode !== null && exitCode !== 0) {
		const output = tailOf(logFile);
		throw new Error(
			`${path.basename(launch.exe)} exited straight away (code ${exitCode}).${output ? ` Its output:\n${output}` : ""}`,
		);
	}

	// The program's own id when it can be found; otherwise the cmd around it, which lasts exactly as long.
	const gamePid = await found;
	const pid = gamePid ?? child.pid;
	const exe = gamePid ? launch.exe : platform.shellExe;

	const priority = PRIORITIES[launch.priority];
	if (priority !== undefined) {
		try {
			os.setPriority(pid, priority);
		} catch {
			// Not fatal; the server just runs at normal priority.
		}
	}

	await recordPid(server.name, pid, exe);
	return { pid };
}

/**
 * Files the start script writes before it launches the program (Steam's steam_appid.txt, say), which a direct
 * launch would otherwise skip. Only inside the program's own folder, and only when they differ from what is there.
 */
export function writeScriptFiles(launch) {
	const fold = (p) => (platform.id === "windows" ? p.toLowerCase() : p);
	const folder = fold(path.resolve(launch.cwd || path.dirname(launch.exe))) + path.sep;
	for (const file of Array.isArray(launch.files) ? launch.files : []) {
		if (typeof file?.path !== "string" || typeof file?.text !== "string") continue;
		const target = path.resolve(file.path);
		if (!fold(target).startsWith(folder)) continue;
		try {
			if (fs.existsSync(target) && fs.readFileSync(target, "utf8") === file.text) continue;
			fs.writeFileSync(target, file.text, "utf8");
		} catch {
			// The program may still start; if it can't, its own log will say why.
		}
	}
}

// ---- reading the log -----------------------------------------------------

const ANSI = /\u001b\[[0-9;?]*[ -/]*[@-~]/g;

/**
 * Read new output since `offset` (or the tail, on first ask). Returns `next`
 * to pass back. If the file shrank — rotation — it starts over from the tail.
 */
export function readServerLog(server, offset) {
	const file = serverLogPath(server);
	let size;
	try {
		size = fs.statSync(file).size;
	} catch {
		return { exists: false, size: 0, next: 0, text: "" };
	}

	const TAIL = 64 * 1024;
	const MAX = 256 * 1024;
	let start = Number.isInteger(offset) && offset >= 0 && offset <= size ? offset : Math.max(0, size - TAIL);
	const length = Math.min(size - start, MAX);
	const buf = Buffer.alloc(length);
	const fd = fs.openSync(file, "r");
	try {
		fs.readSync(fd, buf, 0, length, start);
	} finally {
		fs.closeSync(fd);
	}
	return {
		exists: true,
		size,
		next: start + length,
		reset: offset === undefined || offset > size,
		text: buf.toString("utf8").replace(ANSI, ""),
	};
}

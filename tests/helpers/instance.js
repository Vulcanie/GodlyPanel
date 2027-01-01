import { spawn } from "node:child_process";
import "./winEmulation.js"; // first: it sets up the environment the panel is started with
import { sweepProcessesUnder, copyNodeAs } from "./fakeGame.js";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";

// Boots the real API in a throwaway data folder, on a free port, and gives back
// a client for it. Every API test file starts its own, so they can't affect each
// other, your real GodlyPanel data, or your real game servers: the servers a
// test sees are only the ones it writes into that folder.

export const ROOT = path.resolve(import.meta.dirname, "..", "..");
export const ADMIN = { username: "admin", password: "TestAdmin!2345" };
export const GUEST = { username: "viewer", password: "TestGuest!2345" };

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * Wait until `check()` returns something truthy, and return it; the last answer if it never does within `timeoutMs`.
 * Prefer this to a fixed sleep: a pause long enough on an idle machine is too short on a busy one (the tests run many at a time).
 */
export async function until(check, { timeoutMs = 90_000, everyMs = 250 } = {}) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		const value = await check();
		if (value) return value;
		await sleep(everyMs);
	}
	return check();
}

export function tempDir(label) {
	return fs.mkdtempSync(path.join(os.tmpdir(), `gp-test-${label}-`));
}

export function removeDir(dir) {
	// Windows can hold a just-closed log open for a moment.
	for (let attempt = 0; attempt < 5; attempt += 1) {
		try {
			fs.rmSync(dir, { recursive: true, force: true });
			return;
		} catch {
			Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 200);
		}
	}
}

// A port nobody is using right now. Asking the OS for one (listen on 0) and releasing it is a race when test files run side by side:
// Windows may hand the same just-released port to another file's probe before the first has used it, and a test then fails with
// the port taken. So each test process takes ports from a slice of the range of its own, found by trying to bind them.
const SLICE = 200;
// 140 slices, so that every start stays below the 49000 at which freePort goes back to 20000: a slice past it would
// send several processes to 20000 together.
// Windows numbers processes in fours, which left only 35 of the slices in use there.
const pid = process.platform === "win32" ? process.pid / 4 : process.pid;
let nextPort = 20000 + (pid % 140) * SLICE + Math.floor(Math.random() * 20);
const canBind = (port) =>
	new Promise((resolve) => {
		const probe = net.createServer();
		probe.once("error", () => resolve(false));
		probe.listen(port, "127.0.0.1", () => probe.close(() => resolve(true)));
	});

export async function freePort() {
	for (let tries = 0; tries < 500; tries += 1) {
		const port = nextPort;
		nextPort = nextPort >= 49000 ? 20000 : nextPort + 1;
		if (await canBind(port)) return port;
	}
	throw new Error("no free port found");
}

/** Cookie-keeping HTTP client for the panel's API. */
export class Api {
	constructor(base) {
		this.base = base;
		this.cookie = "";
	}

	async call(method, url, body, { cookie, headers } = {}) {
		const useCookie = cookie ?? this.cookie;
		// fetch() won't send a Host header of the test's choosing (it's a forbidden header), so those calls go through node:http.
		const hostKey = Object.keys(headers ?? {}).find((k) => k.toLowerCase() === "host");
		const send = hostKey
			? () =>
					new Promise((resolve, reject) => {
						const payload = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
						const req = http.request(
							this.base + url,
							{
								method,
								headers: { "Content-Type": "application/json", ...(useCookie ? { Cookie: useCookie } : {}), ...headers },
							},
							(res) => {
								const chunks = [];
								res.on("data", (c) => chunks.push(c));
								res.on("end", () => {
									const out = new Headers();
									for (const [k, v] of Object.entries(res.headers)) for (const x of [].concat(v)) out.append(k, x);
									resolve(new Response(Buffer.concat(chunks), { status: res.statusCode, headers: out }));
								});
							},
						);
						req.on("error", reject);
						req.end(payload);
					})
			: () =>
			fetch(this.base + url, {
				method,
				headers: {
					"Content-Type": "application/json",
					...(useCookie ? { Cookie: useCookie } : {}),
					...headers,
				},
				body: body === undefined ? undefined : JSON.stringify(body),
			});
		let res;
		try {
			try {
				res = await send();
			} catch (e) {
				// The panel closes a connection nobody has used for 5 seconds; a test that waited that long on something else (starting a
				// fake game on a slow machine) finds it reset when it reuses it. Nothing reached the panel, so ask again once.
				if (e.cause?.code !== "ECONNRESET") throw e;
				res = await send();
			}
		} catch (e) {
			// "fetch failed" alone says nothing about why; the cause (reset, refused, timed out) does.
			throw new Error(`${method} ${url}: ${e.message} (${e.cause?.code ?? e.cause?.message ?? "no cause"})`, { cause: e });
		}
		const set = res.headers.get("set-cookie");
		if (set && cookie === undefined) this.cookie = set.split(";")[0];
		const text = await res.text();
		let json;
		try {
			json = JSON.parse(text);
		} catch {
			json = text;
		}
		return { status: res.status, json, headers: res.headers };
	}

	get = (url, opts) => this.call("GET", url, undefined, opts);
	post = (url, body, opts) => this.call("POST", url, body, opts);
	put = (url, body, opts) => this.call("PUT", url, body, opts);
	del = (url, opts) => this.call("DELETE", url, undefined, opts);

	/** A multipart upload; the cookie rides along like any other call. */
	async upload(url, field, filename, bytes) {
		const form = new FormData();
		form.append(field, new Blob([bytes]), filename);
		const res = await fetch(this.base + url, {
			method: "POST",
			headers: this.cookie ? { Cookie: this.cookie } : {},
			body: form,
		});
		const text = await res.text();
		let json;
		try {
			json = JSON.parse(text);
		} catch {
			json = text;
		}
		return { status: res.status, json };
	}

	/**
	 * Like the global fetch(), against this panel: a path instead of a URL, nothing added to the request (no cookie unless the
	 * headers carry one), and a real Response back, so a test can read headers and raw bytes (an image, say).
	 */
	fetch(url, init) {
		return fetch(this.base + url, init);
	}

	/** A cookie for another account, without disturbing this client's own session. */
	async cookieFor({ username, password }, headers = {}) {
		const res = await fetch(this.base + "/api/auth/login", {
			method: "POST",
			headers: { "Content-Type": "application/json", ...headers },
			body: JSON.stringify({ username, password }),
		});
		const set = res.headers.get("set-cookie");
		return set ? set.split(";")[0] : "";
	}
}

/** The daemon under test: GP_GODLYD, else the debug build in rust/target. */
function godlydBinary() {
	if (process.env.GP_GODLYD) return process.env.GP_GODLYD;
	const exe = path.join(ROOT, "rust", "target", "debug", process.platform === "win32" ? "godlyd.exe" : "godlyd");
	if (!fs.existsSync(exe)) throw new Error(`The tests need the daemon: run "cargo build -p godlyd" in rust/, or set GP_GODLYD. Looked for ${exe}`);
	return exe;
}

/**
 * Starts godlyd on a throwaway data folder and a free port.
 * @param {object} [options]
 * @param {object[]|((dir: string) => object[])} [options.servers]  entries written to
 *   servers.json; a function gets the instance's folder, for entries that point into it
 * @param {object}   [options.config]   merged over the minimal test config
 * @param {boolean}  [options.admin]    create the admin (and a guest) account
 * @param {(dir: string, port: number) => void} [options.prepare]  runs before boot, e.g. to make files
 * @param {object}   [options.env]      extra environment for the daemon
 * @param {boolean}  [options.ipc]      give the daemon the desktop shell's stdio channel (ADR-016); messages it sends are
 *   collected in `messages`, and `send(message)` replies to it
 */
export async function startInstance(options = {}) {
	// A port that was free when it was picked can be taken by the time the daemon binds it, when test files run side by
	// side. That says nothing about the panel, so it gets another pair.
	for (let attempt = 1; ; attempt += 1) {
		try {
			return await startOnce(options);
		} catch (err) {
			if (attempt >= 3 || !/cannot listen on/.test(err.message)) throw err;
		}
	}
}

async function startOnce({ servers = [], config = {}, admin = true, prepare, env = {}, ipc = false }) {
	const dir = tempDir("api");
	const port = await freePort();
	prepare?.(dir, port);

	const list = typeof servers === "function" ? servers(dir) : servers;
	fs.writeFileSync(path.join(dir, "servers.json"), JSON.stringify({ schemaVersion: 1, servers: list }));
	fs.writeFileSync(
		path.join(dir, "config.json"),
		JSON.stringify({
			http: { port, bindAll: false },
			polling: { serversMs: 3000, enableBuildCheck: false, enableServerStats: false },
			...config,
		}),
	);

	const daemonEnv = {
		GP_INTERNAL_PORT: String(await freePort()),
		GP_PROFILES: path.join(ROOT, "games", "runtime", "profiles.toml"),
		GP_GAMES_DIR: path.join(ROOT, "games"),
		GHP_RESOURCE_ROOT: path.join(ROOT, "resources"),
	};
	let daemon = null;
	let daemonLogFd = null;
	const logPath = path.join(dir, "godlyd-test.log");
	const stopDaemon = async () => {
		if (!daemon) return;
		daemon.kill();
		await new Promise((resolve) => (daemon.exitCode !== null ? resolve() : daemon.once("exit", resolve)));
		fs.closeSync(daemonLogFd);
	};
	const messages = [];
	let starts = 0;
	const startDaemon = () => {
		starts += 1;
		daemonLogFd = fs.openSync(logPath, "a");
		daemon = spawn(godlydBinary(), [], {
			env: { ...process.env, ...daemonEnv, ...env, ...(ipc ? { GHP_SHELL_IPC: "stdio" } : {}), GHP_DATA_DIR: dir, GHP_PORT: String(port) },
			stdio: ipc ? ["pipe", "pipe", daemonLogFd] : ["ignore", daemonLogFd, daemonLogFd],
		});
		if (ipc) {
			let pending = "";
			daemon.stdout.on("data", (chunk) => {
				try {
					fs.writeSync(daemonLogFd, chunk);
				} catch {
					// the log is closed already
				}
				pending += chunk.toString("utf8");
				let at;
				while ((at = pending.indexOf("\n")) >= 0) {
					const line = pending.slice(0, at).replace(/\r$/, "");
					pending = pending.slice(at + 1);
					if (!line.startsWith("@@gp ")) continue;
					try {
						messages.push(JSON.parse(line.slice(5)));
					} catch {
						// not JSON: not ours
					}
				}
			});
			daemon.stdin.on("error", () => {});
		}
	};

	const waitReady = async (url) => {
		for (let i = 0; i < 80; i += 1) {
			if (daemon.exitCode !== null) return false;
			try {
				// An answer on the port is not enough: it may be another test's panel, with this daemon about to give up.
				// The daemon says it is listening only once it holds its ports.
				const bound = (fs.readFileSync(logPath, "utf8").match(/internal API listening/g) ?? []).length >= starts;
				if (bound && (await fetch(`${url}/api/setup/status`)).ok) return true;
			} catch {
				// not listening yet
			}
			await sleep(250);
		}
		return false;
	};

	startDaemon();
	const base = `http://127.0.0.1:${port}`;
	const api = new Api(base);

	if (!(await waitReady(base))) {
		await stopDaemon();
		throw new Error(`The daemon didn't start.\n${fs.readFileSync(logPath, "utf8").slice(-1500)}`);
	}

	if (admin) {
		const made = await api.post("/api/setup/admin", ADMIN);
		if (made.status !== 200) throw new Error(`Couldn't create the admin: ${JSON.stringify(made.json)}`);
		await api.post("/api/users", { ...GUEST, role: "guest" });
	}

	return {
		dir,
		port,
		base,
		api,
		log: () => fs.readFileSync(logPath, "utf8"),
		messages,
		send: (message) => daemon?.stdin.write(`${JSON.stringify(message)}\n`),
		/** Stops the daemon and starts it again on the same folder and ports (game servers are left running). */
		async restartDaemon() {
			await stopDaemon();
			daemon = null;
			startDaemon();
			if (!(await waitReady(base))) throw new Error("The daemon did not come back.");
		},
		async stop() {
			// GP_TEST_LOG=1 shows the daemon's log at the end of a test file, for working out why a test failed.
			if (process.env.GP_TEST_LOG) {
				const lines = fs.readFileSync(logPath, "utf8").split("\n").filter((l) => !/GET \/api\/(status|operations|activity|server)/.test(l));
				console.log(`----- godlyd log -----\n${lines.slice(-80).join("\n")}`);
			}
			await stopDaemon();
			// Whatever the test started from this folder (stand-in games and the like) goes with it, whatever order its own cleanup ran in.
			if (sweepProcessesUnder(dir) > 0) {
				await sleep(700);
				sweepProcessesUnder(dir);
			}
			removeDir(dir);
		},
	};
}

/** A server entry with sensible defaults, rooted in `dir` so file access is allowed. */
export function serverEntry(dir, overrides = {}) {
	return {
		host: "127.0.0.1",
		type: "custom",
		method: "process",
		installDir: dir,
		workingDir: dir,
		...overrides,
	};
}

const standIns = [];

/**
 * Run a long-lived stand-in "game" from inside `dir`: a copy of node.exe under its own
 * image name. A server only owns a process that runs from its own folder, so tests that
 * need a server to look online can't just point at the node.exe running the test.
 * Returns the image name to use as the server's processName. Stopped by stopStandIns().
 */
export function runStandIn(dir, image) {
	fs.mkdirSync(dir, { recursive: true });
	const exe = path.join(dir, image);
	copyNodeAs(exe);
	const child = spawn(exe, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore", windowsHide: true });
	standIns.push(child);
	return image;
}

export function stopStandIns() {
	for (const child of standIns.splice(0)) {
		try {
			child.kill();
		} catch {}
	}
}

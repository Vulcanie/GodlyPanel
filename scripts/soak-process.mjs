// Soak test for the process engine (S4 exit criterion: 24 h with 20 fake servers).
//
//   GP_TARGET=rust GP_PROCESS_OWNER=rust node scripts/soak-process.mjs [--servers 20] [--hours 24] [--cycle-sec 20]
//   GP_TARGET=rust GP_PROCESS_OWNER=rust node scripts/soak-process.mjs --minutes 5      (a quick check)
//
// Starts the daemon and the Node app against N fake game servers, brings them all up, then keeps churning: each cycle it stops and
// restarts a few servers and crashes one (the fake game's own "crash" command, which the supervisor must bring back). Every cycle it
// checks that what the status API says matches what was asked for, and every few minutes it samples the memory of both processes.
// It fails (exit 1) if a server stays wrong for more than a minute, if the status route stops answering, or if memory has grown by more
// than half after the first ten minutes. Needs `cargo build -p godlyd` first (or GP_GODLYD).

import net from "node:net";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { startInstance, freePort, sleep } from "../tests/helpers/instance.js";
import { makeFakeGame, killFakeGames } from "../tests/helpers/fakeGame.js";

const arg = (name, fallback) => {
	const i = process.argv.indexOf(`--${name}`);
	return i > 0 ? process.argv[i + 1] : fallback;
};
const COUNT = Number(arg("servers", 20));
const DURATION_MS = arg("minutes") ? Number(arg("minutes")) * 60_000 : Number(arg("hours", 24)) * 3_600_000;
const CYCLE_MS = Number(arg("cycle-sec", 20)) * 1000;
const STUCK_MS = 60_000;

if (process.env.GP_TARGET !== "rust" || process.env.GP_PROCESS_OWNER !== "rust") {
	console.error("Run with GP_TARGET=rust and GP_PROCESS_OWNER=rust (see the header of this file).");
	process.exit(2);
}

/** Resident memory in MB of the processes with this image name, summed; null when none or unreadable. */
function rssMb(image) {
	try {
		if (process.platform === "win32") {
			const out = execFileSync("tasklist", ["/FI", `IMAGENAME eq ${image}.exe`, "/FO", "CSV", "/NH"], { encoding: "utf8" });
			const kb = [...out.matchAll(/"([\d,]+) K"/g)].map((m) => Number(m[1].replaceAll(",", "")));
			return kb.length ? kb.reduce((a, b) => a + b, 0) / 1024 : null;
		}
		const out = execFileSync("ps", ["-C", image, "-o", "rss="], { encoding: "utf8" });
		const kb = out.split("\n").map((l) => Number(l.trim())).filter(Boolean);
		return kb.length ? kb.reduce((a, b) => a + b, 0) / 1024 : null;
	} catch {
		return null;
	}
}

const folders = [];
const panel = await startInstance({
	config: { recovery: { graceSec: 5, maxRestarts: 1000, windowMin: 60, startupGraceMin: 2 } },
	servers: (dir) =>
		Array.from({ length: COUNT }, (_, i) => {
			const folder = path.join(dir, `soak${i}`);
			folders.push(folder);
			return makeFakeGame(folder, { name: `Soak ${i}`, rconPort: 41000 + i, exe: `gp-soak-${i}.exe` });
		}),
});
const api = panel.api;
const names = Array.from({ length: COUNT }, (_, i) => `Soak ${i}`);
const enc = encodeURIComponent;

const wanted = new Map(names.map((n) => [n, false])); // what the soak last asked for
const wrongSince = new Map();
const dumped = new Set(); // servers whose activity was already printed for being stuck
const stats = { cycles: 0, stops: 0, starts: 0, crashes: 0, errors: 0, statusFailures: 0, worstWrongMs: 0 };
const memory = [];
let baseline = null;

async function control(name, action) {
	// A stop answers as soon as it is under way and the old process takes a few seconds to go, so a start straight after is refused
	// (busy, then "already running"). Wait that out the way a person would.
	let r = await api.post(`/api/control/${enc(name)}/${action}`);
	for (let i = 0; i < 30 && action === "start" && r.status === 409; i++) {
		await sleep(1000);
		r = await api.post(`/api/control/${enc(name)}/${action}`);
	}
	if (r.status !== 200 && (r.status !== 409 || action === "start")) {
		stats.errors += 1;
		console.warn(`[soak] ${action} ${name}: ${r.status} ${JSON.stringify(r.json)}`);
	}
	return r;
}

async function check(now) {
	const r = await api.get("/api/status");
	if (r.status !== 200) {
		stats.statusFailures += 1;
		return;
	}
	for (const name of names) {
		const online = r.json[name]?.online === true;
		if (online === wanted.get(name)) {
			wrongSince.delete(name);
			continue;
		}
		const since = wrongSince.get(name) ?? now;
		wrongSince.set(name, since);
		stats.worstWrongMs = Math.max(stats.worstWrongMs, now - since);
		if (now - since > 30_000 && !dumped.has(name)) {
			dumped.add(name);
			const a = await api.get(`/api/activity?server=${enc(name)}&limit=8`);
			console.warn(`[soak] recent activity for ${name}: ${JSON.stringify(a.json)}`);
			const open = await new Promise((res) => {
				const sock = net.connect(41000 + names.indexOf(name), "127.0.0.1");
				sock.once("connect", () => (sock.destroy(), res(true)));
				sock.once("error", () => res(false));
			});
			console.warn(`[soak] ${name} rcon port accepts connections: ${open}`);
			if (process.platform === "win32") {
				const folder = folders[names.indexOf(name)];
				const ps = `Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -like '${folder}\*' } | ForEach-Object { "$($_.ProcessId) $($_.Name) $($_.CommandLine)" }`;
				console.warn(`[soak] processes under ${name}: ${execFileSync("powershell", ["-NoProfile", "-Command", ps], { encoding: "utf8" }).trim() || "(none)"}`);
			}
		}
		if (now - since > 30_000) console.warn(`[soak] ${name} wanted ${wanted.get(name) ? "online" : "offline"} but is ${online ? "online" : "offline"} for ${Math.round((now - since) / 1000)} s: ${JSON.stringify(r.json[name])}`);
	}
}

const pick = (n) => [...names].sort(() => Math.random() - 0.5).slice(0, n);
const started = Date.now();
console.log(`[soak] ${COUNT} servers, ${Math.round(DURATION_MS / 60000)} min, a cycle every ${CYCLE_MS / 1000}s. Instance in ${panel.dir}`);

try {
	for (const name of names) {
		await api.put(`/api/server/${enc(name)}/options`, { autoRestart: true });
		wanted.set(name, true);
		await control(name, "start");
		stats.starts += 1;
		await sleep(400);
	}
	let lastSample = 0;
	while (Date.now() - started < DURATION_MS) {
		await sleep(CYCLE_MS);
		stats.cycles += 1;
		const now = Date.now();

		for (const name of pick(2)) {
			if (!wanted.get(name)) continue;
			wanted.set(name, false);
			await control(name, "stop");
			stats.stops += 1;
		}
		for (const name of names.filter((n) => !wanted.get(n)).slice(0, 3)) {
			wanted.set(name, true);
			await control(name, "start");
			stats.starts += 1;
		}
		const victim = pick(1)[0];
		if (wanted.get(victim)) {
			// The fake game exits on this; the supervisor must start it again (wanted stays true).
			await api.post(`/api/control/${enc(victim)}/rcon`, { command: "crash" });
			stats.crashes += 1;
		}

		await check(now);

		if (now - lastSample > 5 * 60_000) {
			lastSample = now;
			const sample = { at: Math.round((now - started) / 60000), godlyd: rssMb("godlyd"), node: rssMb("node") };
			memory.push(sample);
			console.log(`[soak] ${sample.at} min: godlyd ${sample.godlyd?.toFixed(0)} MB, node ${sample.node?.toFixed(0)} MB, ${JSON.stringify(stats)}`);
			if (!baseline && sample.at >= 10) baseline = sample;
		}
	}
} finally {
	for (const f of folders) killFakeGames(f);
	await panel.stop();
}

const last = memory.at(-1);
const grew = baseline && last && ["godlyd", "node"].some((k) => baseline[k] && last[k] > baseline[k] * 1.5);
const stuck = stats.worstWrongMs > STUCK_MS;
console.log(`[soak] done: ${JSON.stringify(stats)}`);
if (grew) console.error(`[soak] FAIL: memory grew by more than half (${JSON.stringify(baseline)} -> ${JSON.stringify(last)})`);
if (stuck) console.error(`[soak] FAIL: a server stayed wrong for ${Math.round(stats.worstWrongMs / 1000)} s`);
if (stats.statusFailures) console.error(`[soak] FAIL: the status route failed ${stats.statusFailures} times`);
process.exit(grew || stuck || stats.statusFailures ? 1 : 0);

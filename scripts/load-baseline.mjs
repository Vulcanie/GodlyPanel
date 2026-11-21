// Load baseline for godlyd: 100 servers in servers.json, 3 of them running, 30 live-update (SSE) clients.
//   GP_GODLYD=<godlyd binary> node scripts/load-baseline.mjs
// Reports working set, GET /api/status latency, and how long a status change takes to reach every client.
import { execFileSync } from "node:child_process";
import path from "node:path";
import { startInstance, serverEntry, runStandIn, stopStandIns, sleep, until } from "../tests/helpers/instance.js";

const SERVERS = 100;
const RUNNING = 3;
const CLIENTS = 30; // the hub allows 32 per viewer

const rssMb = (port) => {
	const ps = `(Get-Process -Id (Get-NetTCPConnection -LocalPort ${port} -State Listen | Select-Object -First 1).OwningProcess).WorkingSet64`;
	return Math.round(Number(execFileSync("powershell", ["-NoProfile", "-Command", ps], { encoding: "utf8" }).trim()) / 1048576);
};
const pct = (sorted, p) => sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))];

const names = Array.from({ length: SERVERS }, (_, i) => `Load ${String(i).padStart(3, "0")}`);
const images = new Map();
const panel = await startInstance({
	servers: (dir) =>
		names.map((name, i) => {
			const folder = path.join(dir, `s${i}`);
			const entry = serverEntry(folder, { name });
			if (i < RUNNING) {
				images.set(name, `gp-load-${i}.exe`);
				entry.processName = `gp-load-${i}.exe`;
				runStandIn(folder, `gp-load-${i}.exe`);
			}
			return entry;
		}),
});
try {
	await until(async () => (await panel.api.get("/api/status")).json[names[0]]?.online === true, { timeoutMs: 30_000 });
	await sleep(5000);
	const idle = rssMb(panel.port);

	const times = [];
	for (let i = 0; i < 200; i += 1) {
		const t = performance.now();
		await panel.api.get("/api/status");
		times.push(performance.now() - t);
	}
	times.sort((a, b) => a - b);

	// SSE fan-out: every client records when it sees a frame that mentions the stopped server as offline.
	const arrivals = [];
	const readers = [];
	let stoppedAt = 0;
	for (let c = 0; c < CLIENTS; c += 1) {
		const res = await fetch(`${panel.base}/api/events`, { headers: { Cookie: panel.api.cookie } });
		readers.push(
			(async () => {
				const decoder = new TextDecoder();
				let text = "";
				for await (const chunk of res.body) {
					text += decoder.decode(chunk, { stream: true });
					if (stoppedAt && text.includes(names[0]) && /offline|"online":false/.test(text.slice(-2000)) && !arrivals[c]) {
						arrivals[c] = performance.now() - stoppedAt;
					}
					if (text.length > 100000) text = text.slice(-4000);
				}
			})().catch(() => {}),
		);
	}
	await sleep(3000);
	const withClients = rssMb(panel.port);
	stoppedAt = performance.now();
	await panel.api.post(`/api/control/${encodeURIComponent(names[0])}/stop`);
	await until(async () => arrivals.filter(Boolean).length >= CLIENTS, { timeoutMs: 20_000, everyMs: 100 });
	const got = arrivals.filter(Boolean).sort((a, b) => a - b);

	console.log(
		JSON.stringify(
			{
				servers: SERVERS,
				running: RUNNING,
				sseClients: CLIENTS,
				idleRssMB: idle,
				rssWithClientsMB: withClients,
				statusMs: { avg: +(times.reduce((a, b) => a + b, 0) / times.length).toFixed(2), p95: +pct(times, 0.95).toFixed(2), max: +times[times.length - 1].toFixed(2) },
				fanOut: { delivered: got.length, firstMs: got[0] && Math.round(got[0]), lastMs: got.length && Math.round(got[got.length - 1]) },
			},
			null,
			1,
		),
	);
} finally {
	stopStandIns();
	await panel.stop();
}
process.exit(0);

// How much does godlyd add to a request it only forwards? Runs the Node app behind the daemon (as GP_TARGET=rust does),
// sends the same GET straight to Node and through the daemon, and compares the latency percentiles.
// Needs: cargo build --release -p godlyd (or GP_GODLYD=...). Usage: GP_TARGET=rust node scripts/bench-proxy.mjs [requests]
import http from "node:http";
import { startInstance } from "../tests/helpers/instance.js";

process.env.GP_TARGET = "rust";
const N = Number(process.argv[2] ?? 3000);
const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });

function once(base, path) {
	return new Promise((resolve, reject) => {
		const t0 = process.hrtime.bigint();
		http
			.get(`${base}${path}`, { agent }, (res) => {
				res.resume();
				res.on("end", () => resolve(Number(process.hrtime.bigint() - t0) / 1e6));
			})
			.on("error", reject);
	});
}

async function sample(base, path) {
	for (let i = 0; i < 200; i += 1) await once(base, path); // warm up
	const times = [];
	for (let i = 0; i < N; i += 1) times.push(await once(base, path));
	times.sort((a, b) => a - b);
	const at = (p) => times[Math.min(times.length - 1, Math.floor((p / 100) * times.length))];
	return { p50: at(50), p95: at(95), p99: at(99), max: times[times.length - 1] };
}

const inst = await startInstance({ admin: false });
try {
	// GET /api/auth/join is answered by Node, so this measures the forward, not Rust's own routes.
	const path = "/api/auth/join";
	const direct = await sample(inst.upstreamBase, path);
	const proxied = await sample(inst.base, path);
	const fmt = (r) => Object.entries(r).map(([k, v]) => `${k}=${v.toFixed(2)}ms`).join("  ");
	console.log(`direct to Node : ${fmt(direct)}`);
	console.log(`through godlyd : ${fmt(proxied)}`);
	console.log(`added          : p50=${(proxied.p50 - direct.p50).toFixed(2)}ms  p99=${(proxied.p99 - direct.p99).toFixed(2)}ms  (target: p99 under 5ms)`);
} finally {
	await inst.stop();
}

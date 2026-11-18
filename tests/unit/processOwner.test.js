import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";

// GP_PROCESS_OWNER=rust (ADR-012): the lock, the events and the process calls go to the daemon's internal API. A stub stands in for it.

const calls = [];
let busyWith = null;
const stub = http.createServer((req, res) => {
	let body = "";
	req.on("data", (c) => (body += c));
	req.on("end", () => {
		const json = body ? JSON.parse(body) : null;
		calls.push({ method: req.method, url: req.url, body: json, key: req.headers["x-gp-proxy-key"] });
		const reply = (status, value) => {
			res.writeHead(status, { "content-type": "application/json" });
			res.end(JSON.stringify(value));
		};
		if (req.url === "/internal/ops/acquire") {
			if (busyWith) return reply(409, { error: "busy", code: "server_busy", op: busyWith });
			return reply(200, { token: `t-${calls.length}` });
		}
		if (req.url === "/internal/ops/renew") return reply(200, { ok: true, cancelled: false });
		if (req.url.endsWith("/start")) return reply(200, { success: true, message: "starting", windowMode: "visible" });
		if (req.url.endsWith("/rcon")) return reply(200, { response: `ran ${json.command}` });
		if (req.url === "/internal/snapshot") return reply(200, { statuses: {}, ops: { Other: { op: "update", since: 1 } }, recovery: { Alpha: { gaveUp: true, restartsInWindow: 3, unresponsive: false, seenUp: true } }, intent: {}, streams: 2, at: 1 });
		return reply(200, { ok: true });
	});
});

let ops, hub, control, watcher, client;
before(async () => {
	await new Promise((r) => stub.listen(0, "127.0.0.1", r));
	process.env.GP_PROCESS_OWNER = "rust";
	process.env.GP_INTERNAL_PORT = String(stub.address().port);
	ops = await import("../../src/server/services/serverOps.js");
	hub = await import("../../src/server/services/sseHub.js");
	watcher = await import("../../src/server/services/crashWatcher.js");
	client = await import("../../src/server/services/processClient.js");
});
after(() => {
	delete process.env.GP_PROCESS_OWNER;
	stub.close();
});

const wait = (ms) => new Promise((r) => setTimeout(r, ms));

describe("jobs hold a lease on the daemon's lock", () => {
	it("acquires before the job and releases after, even when it throws", async () => {
		calls.length = 0;
		await assert.rejects(() => ops.runOperation("Alpha", "backup", async () => { throw new Error("boom"); }), /boom/);
		const urls = calls.map((c) => c.url);
		assert.deepEqual(urls, ["/internal/ops/acquire", "/internal/ops/release"]);
		assert.deepEqual(calls[0].body, { name: "Alpha", op: "backup", wait: 0 });
		assert.equal(ops.currentOperation("Alpha"), null);
	});

	it("turns the daemon's busy answer into the usual BusyError", async () => {
		busyWith = "restarting";
		try {
			await assert.rejects(() => ops.runOperation("Alpha", "backup", async () => {}), (e) => e instanceof ops.BusyError && e.op === "restarting" && e.status === 409);
			assert.equal(ops.currentOperation("Alpha"), null, "a refused job leaves nothing behind");
			await assert.rejects(() => ops.runDetached("Alpha", "update", async () => {}), (e) => e instanceof ops.BusyError);
			assert.equal(ops.currentOperation("Alpha"), null);
		} finally {
			busyWith = null;
		}
	});

	it("passes a label change on, and cancel", async () => {
		calls.length = 0;
		await ops.runOperation("Alpha", "stopping", async () => {
			ops.setOperationLabel("Alpha", "backup");
			assert.equal(ops.cancelOperation("Alpha"), true);
			assert.equal(ops.isCancelled("Alpha"), true);
			await wait(30);
		});
		const urls = calls.map((c) => c.url);
		assert.ok(urls.includes("/internal/ops/label") && urls.includes("/internal/ops/cancel"));
		assert.deepEqual(calls.find((c) => c.url === "/internal/ops/label").body.op, "backup");
	});
});

describe("what the daemon says is mirrored", () => {
	it("shows its jobs, its recovery state and its stream count", async () => {
		await client.refreshMirror();
		assert.equal(ops.currentOperation("Other"), "update");
		assert.deepEqual(Object.keys(ops.allOperations()), ["Other"]);
		assert.equal(watcher.recoveryState("Alpha").gaveUp, true);
		assert.equal(hub.clientCount(), 2);
	});
});

describe("events and process calls go to the daemon", () => {
	it("forwards a broadcast with its audience, and defaults a filtered one to admins", async () => {
		calls.length = 0;
		hub.broadcastSseEvent({ type: "a" });
		hub.broadcastSseEvent({ type: "b" }, () => true);
		hub.broadcastSseEvent({ type: "c" }, () => true, { kind: "nonAdmin" });
		hub.dropSessionsFor("u1");
		await wait(50);
		const sent = calls.filter((c) => c.url === "/internal/events").map((c) => c.body.audience);
		assert.deepEqual(sent, [{ kind: "all" }, { kind: "admin" }, { kind: "nonAdmin" }]);
		assert.deepEqual(calls.find((c) => c.url === "/internal/streams/drop").body, { userId: "u1" });
	});

	it("sends the shared key and reports an unreachable daemon as 503", async () => {
		calls.length = 0;
		assert.equal(await client.client.rcon("Alpha", "list"), "ran list");
		assert.equal(typeof calls[0].key, "string");
		const saved = process.env.GP_INTERNAL_PORT;
		process.env.GP_INTERNAL_PORT = "1";
		try {
			await assert.rejects(() => client.client.start("Alpha"), (e) => e.status === 503 && e.code === "engine_unreachable");
		} finally {
			process.env.GP_INTERNAL_PORT = saved;
		}
	});
});

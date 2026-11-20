import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { ADMIN, serverEntry, startInstance } from "../helpers/instance.js";

// What a moderator limited to some servers is told about the others, and what an unexpected action name or time range can do.
// Limiting a moderator to one game only means something if the live stream, the activity list and the log search keep the other
// games' business from them too, not just the buttons.

const MOD = { username: "limitedmod", password: "TestMod!2345" };

describe("a moderator limited to one server", () => {
	let panel;
	let api;
	let base;
	let modCookie;
	let adminCookie;

	before(async () => {
		panel = await startInstance({
			servers: (dir) => {
				for (const name of ["a", "b"]) {
					fs.mkdirSync(path.join(dir, name), { recursive: true });
					fs.writeFileSync(path.join(dir, name, "server.log"), "");
					fs.mkdirSync(path.join(dir, name, "world"), { recursive: true });
					fs.writeFileSync(path.join(dir, name, "world", "level.dat"), "x");
				}
				return [
					serverEntry(path.join(dir, "a"), { name: "Alpha", type: "minecraft", processName: "nope-a.exe", rconPort: 9, rconPassword: "alpha-secret-rcon" }),
					serverEntry(path.join(dir, "b"), { name: "Bravo", type: "minecraft", processName: "nope-b.exe" }),
				];
			},
		});
		api = panel.api;
		adminCookie = await api.cookieFor(ADMIN);
		await api.post("/api/users", { ...MOD, role: "moderator", servers: ["Alpha"] }, { cookie: adminCookie });
		modCookie = await api.cookieFor(MOD);
		base = panel.base;
	});
	after(async () => {
		await panel.stop();
	});

	/**
	 * Writes an event into the activity log the way the panel records one: a line in state/activity.jsonl. The daemon's own
	 * events go out on the live stream as they happen; a line written here is only in the file, so the stream won't carry it.
	 */
	function logActivity({ type, server = null, level = "info", message }) {
		const file = path.join(panel.dir, "state", "activity.jsonl");
		fs.mkdirSync(path.dirname(file), { recursive: true });
		fs.appendFileSync(file, `${JSON.stringify({ t: new Date().toISOString(), type, server, level, message })}\n`);
	}

	/** Open the live stream and collect what arrives until `stop()`. */
	async function listen(cookie) {
		const seen = [];
		const controller = new AbortController();
		const res = await fetch(`${base}/api/events`, { headers: { Cookie: cookie }, signal: controller.signal });
		assert.equal(res.status, 200);
		const reader = res.body.getReader();
		const decoder = new TextDecoder();
		const pump = (async () => {
			try {
				for (;;) {
					const { done, value } = await reader.read();
					if (done) return;
					seen.push(decoder.decode(value));
				}
			} catch {
				// Aborted.
			}
		})();
		return {
			text: () => seen.join(""),
			async stop() {
				controller.abort();
				await pump;
			},
		};
	}

	const until = async (check, ms = 3000) => {
		const end = Date.now() + ms;
		while (Date.now() < end) {
			if (check()) return true;
			await new Promise((r) => setTimeout(r, 25));
		}
		return check();
	};

	it("is not sent the activity of a server it can't reach on the live stream", async () => {
		const stream = await listen(modCookie);
		const adminStream = await listen(adminCookie);
		try {
			// Real events: a backup of each server is recorded in the activity log and sent on the live stream as it happens.
			assert.equal((await api.post("/api/server/Bravo/backups", {}, { cookie: adminCookie })).status < 300, true);
			assert.equal((await api.post("/api/server/Alpha/backups", {}, { cookie: adminCookie })).status < 300, true);
			assert.ok(await until(() => stream.text().includes('"server":"Alpha"'), 20000), "its own server's event arrives");
			assert.ok(await until(() => adminStream.text().includes('"server":"Bravo"'), 20000), "an administrator sees all of them");
			assert.ok(!stream.text().includes('"server":"Bravo"'), "the other server's event does not arrive");
		} finally {
			await stream.stop();
			await adminStream.stop();
		}
	});

	it("is given a full page of its own server's activity, not what is left after other servers' events took the room", async () => {
		// Apart in time, since the list is ordered by it.
		const tick = () => new Promise((r) => setTimeout(r, 5));
		for (let i = 0; i < 3; i += 1) {
			logActivity({ type: "backup.verified", server: "Alpha", message: `Alpha backup ${i}` });
			await tick();
		}
		for (let i = 0; i < 6; i += 1) {
			logActivity({ type: "backup.verified", server: "Bravo", message: `Bravo backup ${i}` });
			await tick();
		}
		const r = await api.get("/api/activity?types=backup.verified&limit=5", { cookie: modCookie });
		assert.equal(r.status, 200);
		assert.equal(r.json.length, 3, "all three of its own, though the newest six were another server's");
		assert.ok(r.json.every((e) => e.server === "Alpha"));
	});

	it("can't use the log search to find out what a password in a log says", async () => {
		const logs = await api.get("/api/server/Alpha/logs", { cookie: modCookie });
		assert.equal(logs.status, 200);
		const captured = logs.json.find((l) => l.name === "Alpha.log" || l.label?.includes("captured"));
		// Put a line in the log the panel captures for the server.
		// The captured output of a server lives under the data folder, one file per server (the daemon's logs/servers folder).
		const file = path.join(panel.dir, "logs", "servers", "Alpha.log");
		fs.mkdirSync(path.dirname(file), { recursive: true });
		fs.writeFileSync(file, "starting up\nconnecting with -ServerPassword=hunter2swordfish and going on\nready\n");
		const id = (await api.get("/api/server/Alpha/logs", { cookie: modCookie })).json.find((l) => l.name === path.basename(file))?.id;
		assert.ok(id, `the captured log is listed (${JSON.stringify(captured)})`);

		// The line is shown masked...
		const read = await api.get(`/api/server/Alpha/logs/${id}`, { cookie: modCookie });
		assert.ok(!JSON.stringify(read.json).includes("hunter2swordfish"));
		// ...and searching for the secret itself finds nothing, so a guess can't be confirmed one piece at a time.
		const guess = await api.get(`/api/server/Alpha/logs/${id}?search=hunter2`, { cookie: modCookie });
		assert.equal(guess.status, 200);
		assert.deepEqual(guess.json.lines, [], "no line comes back for a guess at the hidden part");
		// Searching for the visible words still works, with the secret masked.
		const fair = await api.get(`/api/server/Alpha/logs/${id}?search=going%20on`, { cookie: modCookie });
		assert.equal(fair.json.lines.length, 1);
		assert.ok(!fair.json.lines[0].includes("hunter2"));
		// An administrator sees it all.
		const admin = await api.get(`/api/server/Alpha/logs/${id}?search=hunter2`, { cookie: adminCookie });
		assert.equal(admin.json.lines.length, 1);
	});

	it("refuses an action named after something on every object (\"constructor\" used to hand back the server entry, RCON password and all)", async () => {
		for (const action of ["constructor", "toString", "__proto__", "hasOwnProperty"]) {
			const r = await api.post(`/api/control/Alpha/${action}`, {}, { cookie: adminCookie });
			assert.equal(r.status, 400, `${action}: ${JSON.stringify(r.json)}`);
			assert.ok(!JSON.stringify(r.json).includes("alpha-secret-rcon"));
		}
	});

	it("takes a chart range named after something on every object for the default range", async () => {
		const r = await api.get("/api/metrics/system?range=constructor", { cookie: adminCookie });
		assert.equal(r.status, 200);
		assert.equal(r.json.range, "24h");
	});
});

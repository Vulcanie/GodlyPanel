import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";

// GP_CONTENT_OWNER=rust (ADR-013): godlyd is the one writer of servers.json and serverStore is a client of its /internal/servers
// routes. A stub stands in for the daemon: it keeps the list, writes servers.json in the daemon's format, and answers as the
// routes do (201-style errors 409/404 included). With "node" the file is written here, as before, and the stub is never called.

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "server-store-rust-"));
const FILE = path.join(dir, "servers.json");
process.env.GHP_DATA_DIR = dir;

// --- the stand-in daemon -----------------------------------------------------------------------------------------------------

let list = [];
const calls = [];
let nextId = 1;

/** The daemon's file: schemaVersion, then the servers, tab-indented with a final newline (what Node and Rust both write). */
function daemonWrite() {
	fs.writeFileSync(FILE, `${JSON.stringify({ schemaVersion: 1, servers: list }, null, "\t")}\n`);
}

const find = (name) => list.findIndex((s) => s.name === name);
const duplicate = (name) => `A server named "${name}" already exists.`;
const missing = (name) => `No server named "${name}".`;

const stub = http.createServer((req, res) => {
	let text = "";
	req.on("data", (c) => (text += c));
	req.on("end", () => {
		const body = text ? JSON.parse(text) : null;
		calls.push({ method: req.method, url: req.url, key: req.headers["x-gp-proxy-key"], body });
		const reply = (status, value) => {
			res.writeHead(status, { "content-type": "application/json" });
			res.end(JSON.stringify(value));
		};
		const url = decodeURIComponent(req.url);
		if (url === "/internal/servers" && req.method === "GET") return reply(200, { servers: list });
		if (url === "/internal/servers" && req.method === "POST") {
			if (find(body.name) !== -1) return reply(409, { error: duplicate(body.name) });
			const record = { id: `id-${nextId++}`, createdAt: "2026-01-01T00:00:00.000Z", source: "created", ...body };
			list = [...list, record];
			daemonWrite();
			return reply(200, { server: record });
		}
		if (url === "/internal/servers/bulk" && req.method === "POST") {
			const added = [];
			for (const entry of body.entries) {
				if (find(entry.name) !== -1 || added.some((a) => a.name === entry.name)) continue;
				added.push({ id: `id-${nextId++}`, createdAt: "2026-01-01T00:00:00.000Z", source: "imported", ...entry });
			}
			list = [...list, ...added];
			daemonWrite();
			return reply(200, { added });
		}
		const named = url.match(/^\/internal\/servers\/(.+)$/);
		if (named) {
			const name = named[1];
			const index = find(name);
			if (req.method === "GET") return index === -1 ? reply(404, { error: missing(name) }) : reply(200, { server: list[index] });
			if (index === -1) return reply(404, { error: missing(name) });
			if (req.method === "DELETE") {
				list = list.filter((s) => s.name !== name);
				daemonWrite();
				return reply(200, { ok: true });
			}
			if (req.method === "PATCH") {
				const newName = body.name ?? name;
				if (newName !== name && find(newName) !== -1) return reply(409, { error: duplicate(newName) });
				const updated = { ...list[index], ...body, name: newName };
				list = list.map((s, i) => (i === index ? updated : s));
				daemonWrite();
				return reply(200, { server: updated });
			}
		}
		return reply(404, { error: "no route" });
	});
});

// --- the module under test ---------------------------------------------------------------------------------------------------

let store;
const wait = (ms) => new Promise((r) => setTimeout(r, ms));

before(async () => {
	await new Promise((r) => stub.listen(0, "127.0.0.1", r));
	process.env.GP_INTERNAL_PORT = String(stub.address().port);
	process.env.GP_CONTENT_OWNER = "rust";
	store = await import("../../src/server/data/serverStore.js");
	await store.initServerStore();
});

after(() => {
	delete process.env.GP_CONTENT_OWNER;
	stub.close();
	fs.rmSync(dir, { recursive: true, force: true });
});

const names = () => store.all().map((s) => s.name);

describe("serverStore with godlyd as the content owner (GP_CONTENT_OWNER=rust)", () => {
	it("starts empty when the daemon has not made the file, and does not write it", async () => {
		assert.deepEqual(names(), []);
		assert.equal(fs.existsSync(FILE), false, "Node leaves the file to godlyd");
	});

	it("add goes to the daemon, and the list is current when add returns", async () => {
		calls.length = 0;
		const heard = [];
		const off = store.onChange((_all, change) => heard.push(change));
		const record = await store.add({ name: "Alpha", type: "valheim", port: 2456 });
		off();

		assert.equal(calls[0].method, "POST");
		assert.equal(calls[0].url, "/internal/servers");
		assert.equal(record.name, "Alpha");
		assert.equal(Object.isFrozen(record), true);
		assert.deepEqual(names(), ["Alpha"], "all() is current without waiting");
		assert.equal(store.get("Alpha").port, 2456);
		assert.equal(store.has("Alpha"), true);
		assert.deepEqual(heard, [{ type: "add", name: "Alpha" }]);
		assert.equal(JSON.parse(fs.readFileSync(FILE, "utf8")).servers[0].name, "Alpha");
	});

	it("a duplicate add is refused with the daemon's message and changes nothing", async () => {
		await assert.rejects(() => store.add({ name: "Alpha" }), (err) => err.status === 409 && err.message === duplicate("Alpha"));
		assert.deepEqual(names(), ["Alpha"]);
	});

	it("addMany is one call and one event, and skips names already taken", async () => {
		calls.length = 0;
		const heard = [];
		const off = store.onChange((_all, change) => heard.push(change));
		const added = await store.addMany([{ name: "Alpha" }, { name: "Beta" }, { name: "Gamma" }]);
		off();
		assert.equal(calls.length, 1);
		assert.deepEqual(
			added.map((s) => s.name),
			["Beta", "Gamma"],
		);
		assert.deepEqual(names(), ["Alpha", "Beta", "Gamma"]);
		assert.deepEqual(heard, [{ type: "add-many", count: 2 }]);
	});

	it("update merges the patch and reports a rename", async () => {
		const heard = [];
		const off = store.onChange((_all, change) => heard.push(change));
		const updated = await store.update("Beta", { port: 2457 });
		assert.equal(updated.port, 2457);
		assert.equal(updated.name, "Beta");
		await store.update("Gamma", { name: "Delta" });
		off();
		assert.deepEqual(names(), ["Alpha", "Beta", "Delta"]);
		assert.deepEqual(heard, [
			{ type: "update", name: "Beta", previousName: "Beta" },
			{ type: "update", name: "Delta", previousName: "Gamma" },
		]);
		await assert.rejects(() => store.update("Beta", { name: "Alpha" }), (err) => err.status === 409);
		await assert.rejects(() => store.update("Nope", {}), (err) => err.status === 404 && err.message === missing("Nope"));
	});

	it("remove deletes through the daemon", async () => {
		const heard = [];
		const off = store.onChange((_all, change) => heard.push(change));
		await store.remove("Delta");
		off();
		assert.deepEqual(names(), ["Alpha", "Beta"]);
		assert.deepEqual(heard, [{ type: "remove", name: "Delta" }]);
		await assert.rejects(() => store.remove("Delta"), (err) => err.status === 404);
	});

	it("a change the daemon makes on its own is picked up within the check interval, and listeners hear it", async () => {
		const heard = [];
		const off = store.onChange((_all, change) => heard.push(change));
		// Written behind this process's back, with a different size so the stamp moves even on a coarse clock.
		list = [...list, { id: "x", name: "Written-By-Daemon-With-A-Long-Name", source: "created" }];
		daemonWrite();
		await wait(300);
		assert.ok(names().includes("Written-By-Daemon-With-A-Long-Name"));
		off();
		assert.deepEqual(heard, [{ type: "reload" }]);
	});

	it("reads inside the check interval do not touch the disk again", async () => {
		const before = store.all();
		assert.equal(store.all(), before, "the same array while nothing changes");
		store.all();
		list = [...list, { id: "y", name: "Late", source: "created" }];
		daemonWrite();
		// Within 250 ms of the last check, the stamp is not even looked at.
		await store.get("Alpha");
		assert.equal(store.has("Late"), false);
		await wait(300);
		assert.equal(store.has("Late"), true);
	});
});

describe("serverStore with the file written here (GP_CONTENT_OWNER=node, the default)", () => {
	it("writes servers.json itself, in the same shape, and never calls godlyd", async () => {
		process.env.GP_CONTENT_OWNER = "node";
		calls.length = 0;
		const before = calls.length;
		const record = await store.add({ name: "Local", id: "local-1", createdAt: "2020-01-01T00:00:00.000Z" });
		assert.equal(record.source, "created");
		assert.equal(calls.length, before, "no call to the daemon");
		const text = fs.readFileSync(FILE, "utf8");
		assert.equal(text.endsWith("\t]\n}\n") || text.endsWith("}\n"), true);
		assert.equal(JSON.stringify(JSON.parse(text), null, "\t") + "\n", text, "the same layout as before");
		assert.equal(store.all().at(-1).name, "Local");
	});
});

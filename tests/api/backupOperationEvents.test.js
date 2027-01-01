import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { startInstance, freePort } from "../helpers/instance.js";
import { makeFakeGame } from "../helpers/fakeGame.js";

// The screen holds back buttons the panel would refuse, and it learns what a server is busy with from the live stream.
// A backup or restore that does not announce itself leaves "Restart and use this backup" clickable, and the click is
// turned down with "server busy".

describe("a backup on the live stream", () => {
	let panel;

	before(async () => {
		const rconPort = await freePort();
		panel = await startInstance({
			servers: (dir) => [makeFakeGame(path.join(dir, "fake-events"), { name: "Fake Events", rconPort, exe: "gp-fake-events.exe" })],
		});
	});
	after(() => panel.stop());

	it("says the server is backing up, and then that it is free", async () => {
		const abort = new AbortController();
		const stream = await fetch(`${panel.base}/api/events`, { headers: { Cookie: panel.api.cookie }, signal: abort.signal });
		assert.equal(stream.status, 200);
		const reader = stream.body.getReader();
		const decoder = new TextDecoder();
		let seen = decoder.decode((await reader.read()).value);

		const started = await panel.api.post("/api/server/Fake%20Events/backups", {});
		assert.equal(started.status, 202, JSON.stringify(started.json));

		const operations = () =>
			[...seen.matchAll(/^data: (.*)$/gm)]
				.flatMap((m) => { try { return [JSON.parse(m[1])]; } catch { return []; } })
				.filter((e) => e.type === "server_operation" && e.serverName === "Fake Events")
				.map((e) => e.operation);
		const timer = setTimeout(() => abort.abort(), 15_000);
		try {
			while (!(operations().includes("backing up") && operations().at(-1) === null)) {
				const { done, value } = await reader.read();
				if (done) break;
				seen += decoder.decode(value, { stream: true });
			}
		} catch {
			// Timed out: the assertion below says what was heard.
		}
		clearTimeout(timer);
		abort.abort();
		assert.deepEqual([operations()[0], operations().at(-1)], ["backing up", null], `heard: ${JSON.stringify(operations())}`);
	});
});

import { describe, it } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { startInstance } from "../helpers/instance.js";

// Test files run side by side, and two can pick the same port. The one whose daemon loses the port must not take the
// other panel's answer for its own daemon being ready: every check after that would be against the wrong panel.

describe("the test harness", () => {
	it("doesn't mistake another program on its port for its own daemon", async () => {
		let other;
		const panel = await startInstance({
			prepare: (dir, port) => {
				other ??= http.createServer((req, res) => res.end(JSON.stringify({ someoneElse: true }))).listen(port, "127.0.0.1");
			},
		});
		try {
			const answer = (await panel.api.get("/api/setup/status")).json;
			assert.equal(answer.someoneElse, undefined, "the panel given back is the one this test started");
		} finally {
			await panel.stop();
			other?.close();
		}
	});
});

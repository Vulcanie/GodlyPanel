import { describe, it } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { ROOT, startInstance } from "../helpers/instance.js";
import { FIXTURE_SERVERS, fixtureFileName, record, removeFixtureServers } from "../helpers/golden.js";

// The panel's answers must match the recorded golden fixtures (tests/fixtures/golden), byte for byte in key order, so a
// Rust rewrite can be checked against the same files. Re-record with `node scripts/record-golden.mjs` only when a change is meant.

const FIXTURE_DIR = path.join(ROOT, "tests", "fixtures", "golden");

async function recordOnFreshInstance() {
	const panel = await startInstance({ servers: FIXTURE_SERVERS });
	try {
		return await record(panel);
	} finally {
		await panel.stop();
		removeFixtureServers(panel.dir);
	}
}

describe("golden fixtures", () => {
	it("the panel answers every recorded request as the fixtures say", async () => {
		const recorded = await recordOnFreshInstance();

		const expectedFiles = recorded.map((step, index) => fixtureFileName(index, step.name));
		const committedFiles = fs.readdirSync(FIXTURE_DIR).filter((f) => f.endsWith(".json")).sort();
		const missing = expectedFiles.filter((f) => !committedFiles.includes(f));
		const extra = committedFiles.filter((f) => !expectedFiles.includes(f));
		assert.deepEqual(
			{ missing, extra },
			{ missing: [], extra: [] },
			"the fixtures and the scenario differ: a step has no fixture (missing) or a fixture has no step (extra); re-record with node scripts/record-golden.mjs",
		);

		recorded.forEach((step, index) => {
			const file = expectedFiles[index];
			const fixture = JSON.parse(fs.readFileSync(path.join(FIXTURE_DIR, file), "utf8"));
			assert.deepEqual(step, fixture, `${file} differs from the panel's answer`);
			assert.equal(
				JSON.stringify(step.response.body),
				JSON.stringify(fixture.response.body),
				`${file}: the body's keys or their order differ from the fixture`,
			);
		});
	});

	it("records the same answers on two fresh instances (different folders and ports)", async () => {
		const first = await recordOnFreshInstance();
		const second = await recordOnFreshInstance();
		assert.equal(JSON.stringify(second, null, "\t"), JSON.stringify(first, null, "\t"));
	});
});

// Records the golden fixtures: runs the scenario against a fresh panel and writes tests/fixtures/golden.
// Re-run it only when the panel's behaviour is meant to change; tests/api/golden.test.js fails until the fixtures are re-recorded.
import fs from "node:fs";
import path from "node:path";
import { startInstance } from "../tests/helpers/instance.js";
import { FIXTURE_SERVERS, fixtureFileName, record, removeFixtureServers } from "../tests/helpers/golden.js";

const ROOT = path.resolve(import.meta.dirname, "..");
const OUT = path.join(ROOT, "tests", "fixtures", "golden");

const README = `# Golden fixtures

Recorded request/response pairs from the Node panel, one JSON file per request, in the order they are sent.
The Rust rewrite must answer each request with the same JSON (field order and error shapes included), so these
are its contract. Volatile values are placeholders: <DATA_DIR>, <BASE>, <TIMESTAMP>, <UUID>, <TOKEN>, <NUM>, <PORT>, <COOKIE>.
A response marked \`"mode": "shape"\` in the scenario is recorded as its structure only (every leaf is a type name).

- Re-record: \`node scripts/record-golden.mjs\` (deletes this folder's contents first).
- Check: \`node --test tests/api/golden.test.js\` runs the scenario on a fresh panel and compares with these files.
- The scenario and the normalising rules live in tests/helpers/golden.js.
`;

const panel = await startInstance({ servers: FIXTURE_SERVERS });
let steps;
try {
	steps = await record(panel);
} finally {
	await panel.stop();
	removeFixtureServers(panel.dir);
}

fs.rmSync(OUT, { recursive: true, force: true });
fs.mkdirSync(OUT, { recursive: true });
steps.forEach((step, index) => {
	const file = path.join(OUT, fixtureFileName(index, step.name));
	fs.writeFileSync(file, JSON.stringify(step, null, "\t") + "\n");
});
fs.writeFileSync(path.join(OUT, "README.md"), README);
console.log(`Recorded ${steps.length} golden fixtures in ${path.relative(ROOT, OUT)}`);

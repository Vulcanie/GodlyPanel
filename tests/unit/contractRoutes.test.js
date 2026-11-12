import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { checkRoutesDoc, collectRoutes, renderMarkdown } from "../../scripts/contract-routes.mjs";

// The committed route contract (docs/contract/routes.md) must be what the app serves today. A route added, removed or moved
// without re-running `node scripts/contract-routes.mjs` fails here.

describe("route contract", () => {
	it("docs/contract/routes.md matches the routes the app serves", async () => {
		const { ok, expected, actual, file } = await checkRoutesDoc();
		assert.ok(actual !== null, `${file} is missing; run node scripts/contract-routes.mjs`);
		assert.ok(ok, `${file} is out of date; run node scripts/contract-routes.mjs\n--- expected (first 40 lines) ---\n${expected.split("\n").slice(0, 40).join("\n")}`);
	});

	it("finds the panel's routes with their parameters and sorts them", async () => {
		const routes = await collectRoutes();
		assert.ok(routes.panel.length > 100, "the panel should serve well over a hundred routes");
		assert.ok(routes.panel.some((r) => r.method === "GET" && r.path === "/api/auth/me"));
		assert.ok(routes.panel.some((r) => r.method === "POST" && r.path === "/api/server/:serverName/backups"));
		const sorted = [...routes.panel].sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : a.method < b.method ? -1 : a.method > b.method ? 1 : 0));
		assert.deepEqual(routes.panel.map((r) => `${r.method} ${r.path}`), sorted.map((r) => `${r.method} ${r.path}`));
	});

	it("renders the same text for the same routes, regardless of order", async () => {
		const routes = await collectRoutes();
		const shuffled = { panel: [...routes.panel].reverse(), community: [...routes.community].reverse() };
		assert.equal(renderMarkdown(shuffled), renderMarkdown(routes));
	});
});

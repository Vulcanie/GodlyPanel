import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import { startInstance } from "../helpers/instance.js";

// The create form is told which games have an address for a session field, and gets the public address to fill it from.
// The Discord status post's text (the session and address lines) is built inside the daemon from live poller state and has
// no HTTP surface, so those checks are not converted here; they are in git history at this file's previous revision.

describe("addresses on the create form", () => {
	let panel;
	let api;

	before(async () => {
		panel = await startInstance({});
		api = panel.api;
	});
	after(() => panel.stop());

	it("tells the create form which games have an address for a session field", async () => {
		const templates = (await api.get("/api/templates")).json;
		assert.equal(templates.find((t) => t.id === "minecraft-modpack").sessionIsAddress, true);
		assert.equal(templates.find((t) => t.id === "valheim").sessionIsAddress, false);
		assert.equal(templates.filter((t) => t.sessionIsAddress).length, 1, "only Minecraft; the others' session fields are names");
	});

	it("gives the form the public address to fill it from", async () => {
		assert.equal((await api.get("/api/templates/minecraft-modpack/suggest")).json.publicAddress, "");
		await api.put("/api/settings", { network: { publicAddress: "203.0.113.9" } });
		assert.equal((await api.get("/api/templates/minecraft-modpack/suggest")).json.publicAddress, "203.0.113.9");
	});
});

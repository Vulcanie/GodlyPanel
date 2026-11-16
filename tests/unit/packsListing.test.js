import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { listTemplates } from "../../src/server/services/serverCreationService.js";
import { getPack } from "../../src/server/games/packRuntime.js";
import { GAME_TEMPLATES } from "../../src/server/data/gameTemplates.js";

// GET /templates lists a game from its pack when the pack has a [ui] table; the listing must equal the one the JS definition gives.
const json = (x) => JSON.parse(JSON.stringify(x));

describe("pack-derived /templates listing", () => {
	const fromJs = new Map(listTemplates({ fromPacks: false }).map((t) => [t.id, t]));
	const fromPacks = listTemplates();

	it("lists the same games in the same order", () => {
		assert.deepEqual(fromPacks.map((t) => t.id), [...fromJs.keys()]);
	});

	for (const t of GAME_TEMPLATES) {
		const pack = getPack(t.id);
		if (!pack?.ui) continue;
		it(`${t.id}: pack listing equals the JS listing`, () => {
			assert.deepEqual(json(fromPacks.find((x) => x.id === t.id)), json(fromJs.get(t.id)));
		});
	}

	it("most games are listed from packs", () => {
		const n = GAME_TEMPLATES.filter((t) => getPack(t.id)?.ui).length;
		assert.ok(n >= 70, `only ${n} games listed from packs`);
	});
});

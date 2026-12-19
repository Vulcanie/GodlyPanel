import { test } from "node:test";
import assert from "node:assert/strict";
import { GAME_TEMPLATES } from "../../src/server/data/gameTemplates.js";

const asa = GAME_TEMPLATES.find((t) => t.id === "ark-asa");

test("the ARK: Survival Ascended map list has the newer maps", () => {
	const codes = asa.mapChoices.map((m) => m.code);
	for (const code of ["Astraeos_WP", "LostColony_WP", "Dragontopia_WP", "Genesis_WP", "BobsMissions_WP"]) {
		assert.ok(codes.includes(code), `${code} is missing`);
	}
});

test("every ARK: Survival Ascended map code is unique and a plain map name", () => {
	const codes = asa.mapChoices.map((m) => m.code);
	assert.equal(new Set(codes).size, codes.length);
	for (const code of codes) assert.match(code, /^[A-Za-z0-9]+_WP$/);
	for (const m of asa.mapChoices) assert.ok(m.label.trim());
});

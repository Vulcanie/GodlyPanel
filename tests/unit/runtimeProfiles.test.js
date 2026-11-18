import { describe, it } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { parse } from "smol-toml";
import { getSaveCommand, getSavePauseCommands, getBroadcastCommand, answersNothing, stopCommandFor } from "../../src/server/services/gameCommands.js";
import { stopGraceMs } from "../../src/server/services/serverControl.js";

// games/runtime/profiles.toml is the data copy of the per-game knowledge in the JS. Until the JS goes (S9) this keeps the two equal.
const file = parse(fs.readFileSync(path.resolve("games/runtime/profiles.toml"), "utf8"));
const TYPES = ["ark", "minecraft", "conan", "Palword", "rust", "zomboid", "valheim", "satisfactory", "scum", "7days", "enshrouded", "icarus", "somethingelse"];
const profile = (type) => ({ ...file.default, ...(file.game.find((g) => g.type === type) ?? {}) });

describe("runtime profiles equal the JS per-game rules", () => {
	it("has a known schema, a default and unique types", () => {
		assert.equal(file.schema, 1);
		assert.ok(file.default.stop_command);
		const types = file.game.map((g) => g.type);
		assert.equal(new Set(types).size, types.length);
	});

	for (const type of TYPES) {
		it(`${type}: commands, grace and dialect`, () => {
			const server = { type };
			const p = profile(type);
			assert.equal(p.save ?? null, getSaveCommand(server), "save");
			const pause = getSavePauseCommands(server);
			assert.deepEqual(p.save_pause_off ? { off: p.save_pause_off, on: p.save_pause_on } : null, pause, "save pause");
			const msg = 'hi "there"';
			const bc = p.broadcast
				? p.broadcast.replace("{message}", p.broadcast_quotes === "apostrophe" ? msg.replace(/"/g, "'") : msg)
				: null;
			assert.equal(bc, getBroadcastCommand(server, msg), "broadcast");
			assert.equal(p.stop_command, stopCommandFor(server), "stop");
			assert.equal(p.stop_grace_secs * 1000, stopGraceMs(server), "grace");
			for (const command of ["say hello", "say", "listplayers", "saysomething"]) {
				const matches = p.no_reply ? new RegExp(p.no_reply).test(command) : false;
				assert.equal(matches, answersNothing(server, command), `no_reply ${command}`);
			}
			assert.equal(p.rcon_dialect === "sequential", type === "conan" || type === "Palword", "dialect");
		});
	}
});

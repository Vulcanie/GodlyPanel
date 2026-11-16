import { describe, it } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parse as parseToml } from "smol-toml";

// docs/game-packs/pack-schema-v1.json is the structural contract for other readers of the packs (editors, the Rust daemon).
// Every shipped pack must satisfy it. ajv comes in through electron-builder, so the check is skipped where it is absent.
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const schema = JSON.parse(fs.readFileSync(path.join(root, "docs/game-packs/pack-schema-v1.json"), "utf8"));
let validate = null;
try {
	const { default: Ajv } = await import("ajv");
	validate = new Ajv({ allErrors: true, strict: false }).compile(schema);
} catch {
	/* ajv not installed */
}
const skip = validate ? false : "ajv is not installed";

const dir = path.join(root, "games");
const packs = fs.readdirSync(dir).filter((f) => f.endsWith(".toml"));
const problems = (obj) => (validate(obj) ? [] : validate.errors.map((e) => `${e.instancePath} ${e.message}`));

describe("pack JSON schema", { skip }, () => {
	it("found packs to check", () => assert.ok(packs.length >= 80));
	for (const f of packs) {
		it(`${f} satisfies the schema`, () => {
			assert.deepEqual(problems(parseToml(fs.readFileSync(path.join(dir, f), "utf8"))), []);
		});
	}

	const minimal = () => ({ schema: 1, game: { id: "x", name: "X", type: "x", method: "process" }, launch: { exe: "a.exe" } });
	it("accepts a minimal pack", () => assert.deepEqual(problems(minimal()), []));
	it("rejects an unknown top-level table", () => assert.notDeepEqual(problems({ ...minimal(), bogus: {} }), []));
	it("rejects a path with ..", () => {
		const p = minimal();
		p.backup = [{ path: "a/../b" }];
		assert.notDeepEqual(problems(p), []);
	});
	it("rejects a Windows drive path", () => {
		const p = minimal();
		p.log = [{ kind: "file", path: "C:/x" }];
		assert.notDeepEqual(problems(p), []);
	});
	it("rejects a launch with no exe", () => {
		const p = minimal();
		p.launch = { args: [] };
		assert.notDeepEqual(problems(p), []);
	});
	it("rejects a field of an unknown type", () => {
		const p = minimal();
		p.field = [{ key: "a", type: "float" }];
		assert.notDeepEqual(problems(p), []);
	});
	it("rejects a line_set key with a space", () => {
		const p = minimal();
		p.install_step = [{ type: "line_set", path: "a.cfg", set: { "bad key": "1" } }];
		assert.notDeepEqual(problems(p), []);
	});
	it("rejects a workshop_download missing its layout", () => {
		const p = minimal();
		p.install_step = [{ type: "workshop_download", app_id: "1", ids: "mods", to: "m" }];
		assert.notDeepEqual(problems(p), []);
	});
});

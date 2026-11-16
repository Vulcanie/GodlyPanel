import { describe, it } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { packModules } from "../../src/server/games/packTemplate.js";

// The pack adapter (packTemplate.js) must give the panel what each old JS definition gave it: the saved server entry,
// the backup and log lists, the mod block, the launch-options flag and the config files. The expected values are
// tests/fixtures/games-golden.json, taken from the JS definitions before they were deleted (backup and log paths
// normalised to be relative to the install folder; warnings and files are the packs' own output).

const root = path.resolve(import.meta.dirname, "../..");
const golden = JSON.parse(fs.readFileSync(path.join(root, "tests/fixtures/games-golden.json"), "utf8"));
const bs = String.fromCharCode(92);
const rel = (v) => (typeof v === "string" ? v.split(bs).join("/").replace("C:/s/x/", "").replace(/^C:\/s\/x$/, "") : v);
const strip = (o) => JSON.parse(JSON.stringify(o ?? null));
const norm = (e) => {
	const o = { ...e };
	for (const k of ["configPath", "startScriptPath", "workingDir"]) o[k] = rel(o[k]);
	if (!o.updateAppId) delete o.steamCmdPath;
	if (o.configPaths) o.configPaths = Object.fromEntries(Object.entries(o.configPaths).map(([k, v]) => [k, rel(v)]));
	return o;
};
const normBase = (paths) =>
	(paths ?? []).map((p) => {
		const o = { ...p };
		if (typeof o.rel === "string") o.rel = o.rel.split(bs).join("/");
		return o;
	});

describe("pack adapter against the golden fixtures", () => {
	for (const pm of packModules()) {
		const id = pm.template.id;
		const g = golden[id];
		if (!g) continue;
		it(`${id}`, async () => {
			const params = g.params;
			assert.deepEqual(strip(norm(pm.template.buildServerEntry(params))), g.entry, "entry");
			assert.equal(pm.template.buildStartScriptFilename(params), g.startScriptFilename);
			assert.deepEqual(strip(normBase(pm.backup?.paths)), g.backup, "backup");
			assert.deepEqual(strip(normBase(pm.logs)), g.logs, "logs");
			assert.equal(Boolean(pm.launchOptions), g.launchOptions, "launchOptions");
			assert.deepEqual(strip(pm.mods), g.mods, "mods");
			const scalars = {};
			for (const k of Object.keys(g.scalars)) scalars[k] = pm.template[k] ?? null;
			assert.deepEqual(strip(scalars), g.scalars, "template scalars");
			assert.deepEqual(strip(pm.template.ports), g.ports, "ports");
			assert.deepEqual(strip(pm.template.fieldMeta), g.fieldMeta, "fieldMeta");
			assert.deepEqual(strip(pm.template.mapChoices), g.mapChoices, "mapChoices");
			assert.deepEqual(strip(pm.template.fields), g.fields, "fields");
			assert.deepEqual(strip(pm.template.implicitPorts), g.implicitPorts, "implicitPorts");
			const files = {};
			for (const f of pm.template.buildExtraFiles?.(params) ?? []) files[f.relPath.split(bs).join("/")] = String(f.content);
			assert.deepEqual(files, g.files, "config files");
			const w = pm.template.postWrite ? await pm.template.postWrite(params, { log() {} }) : null;
			assert.deepEqual(w?.warnings ?? [], g.warnings, "warnings");
		});
	}
	it("covers every registered pack game", () => {
		assert.deepEqual(packModules().map((m) => m.template.id).sort(), Object.keys(golden).sort());
	});
});

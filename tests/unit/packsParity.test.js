import { describe, it } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { loadAllPacks, buildLaunch, buildConfigFiles, resolveValues } from "../../src/server/games/packs.js";

// Parity between each game pack (games/<id>.toml) and its old JS definition (src/server/data/games/<id>.js):
// the pack's argv must equal the old start script's command line, parsed the way Windows parses it, and the pack's
// config files must equal what the old buildConfigFile wrote, byte for byte. Reads real .bat files, so Windows only.

const onWindows = process.platform === "win32";
const root = path.resolve(import.meta.dirname, "../..");
const packs = loadAllPacks(path.join(root, "games"));

/** Split a command line into arguments with the usual Windows rules for quotes and backslashes. */
export function splitWindowsArgs(line) {
	const args = [];
	let cur = "";
	let inQuotes = false;
	let started = false;
	for (let i = 0; i < line.length; i += 1) {
		const c = line[i];
		if (c === "\\") {
			let n = 0;
			while (line[i] === "\\") (n += 1), (i += 1);
			if (line[i] === '"') {
				cur += "\\".repeat(Math.floor(n / 2));
				if (n % 2) cur += '"';
				else inQuotes = !inQuotes;
				started = true;
			} else {
				cur += "\\".repeat(n);
				i -= 1;
				started = true;
			}
		} else if (c === '"') {
			inQuotes = !inQuotes;
			started = true;
		} else if (/\s/.test(c) && !inQuotes) {
			if (started) args.push(cur);
			cur = "";
			started = false;
		} else {
			cur += c;
			started = true;
		}
	}
	if (started) args.push(cur);
	return args;
}

// Setting sets every game is run through. Per-game extras come from games/parity/<id>.json when a game needs them.
const BASE = { name: "My Lab Server", sessionName: "Friends Lab", serverPassword: "join-me", adminPassword: "boss-pass", rconPassword: "rcon-pass", port: 8950, queryPort: 8952 };
const VARIANTS = [
	{},
	{ serverPassword: "", adminPassword: undefined, rconPassword: "" },
	{ sessionName: "" },
	{ maxPlayers: 12 },
	{ maxPlayers: 500 },
	{ maxPlayers: 0 },
	{ maxPlayers: "abc" },
	{ maxPlayers: 8.9 },
	{ gslt: "ABCDEF0123456789ABCDEF0123456789" },
	{ sessionName: "back\\slash" },
	{ sessionName: "semi;colon" },
	{ sessionName: "a//b" },
];

function extrasFor(id) {
	const file = path.join(root, "games", "parity", `${id}.json`);
	return fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, "utf8")) : { variants: [] };
}

const golden = JSON.parse(fs.readFileSync(path.join(root, "tests/fixtures/pack-variants-golden.json"), "utf8"));
const sha = (s) => crypto.createHash("sha1").update(String(s)).digest("hex");

describe("game packs match the recorded output of their old definitions", { skip: !onWindows && "reads Windows paths" }, () => {
	for (const [id, pack] of packs) {
		it(`${id}: argv, cwd, exe and config files`, () => {
			const rec = golden[id];
			assert.ok(rec, "no golden record for " + id);
			const extras = extrasFor(id);
			const all = [...VARIANTS, ...extras.variants];
			const layout = pack.install?.layout_root ?? "";
			const base = layout ? path.join("C:/base", ...layout.split("/")) : "C:/base";
			for (const r of rec) {
				const variant = all[r.i];
				const raw = { ...BASE, ...(extras.base ?? {}), ...variant, installDir: "C:\\base", steamCmdExe: "C:\steamcmd\steamcmd.exe", slug: "my-lab-server", instanceSlug: "my-lab-server" };
				if (r.threw) {
					assert.throws(() => buildLaunch(pack, resolveValues(pack, raw), "windows"), undefined, `old code rejects ${JSON.stringify(variant)} but the pack accepts it`);
					continue;
				}
				const got = buildLaunch(pack, resolveValues(pack, raw), "windows");
				const gotExe = path.join(base, got.cwd, got.exe);
				const rel = (p) => path.relative(path.normalize(base), path.normalize(p)).split(String.fromCharCode(92)).join("/").toLowerCase();
				assert.equal(rel(path.extname(got.exe) ? gotExe : gotExe + ".exe"), r.exe, "exe");
				assert.equal(rel(path.join(base, got.cwd)), r.cwd, "cwd");
				assert.deepEqual(got.args, r.args, `argv for ${JSON.stringify(variant)}`);
				const join2 = (a, b) => (a ? `${a}/${b}` : b);
				const gotFiles = buildConfigFiles(pack, resolveValues(pack, raw))
					.map((x) => ({ path: join2(layout, x.path), sha: sha(x.content), len: String(x.content).length }))
					.sort((a, b) => a.path.localeCompare(b.path));
				assert.deepEqual(gotFiles, r.files, `config files for ${JSON.stringify(variant)}`);
			}
		});
	}
});

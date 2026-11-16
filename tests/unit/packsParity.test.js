import { describe, it } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { loadAllPacks, buildLaunch, buildConfigFiles, resolveValues } from "../../src/server/games/packs.js";
import { deriveLaunch } from "../../src/server/services/batchLaunch.js";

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

describe("game packs match their old definitions", { skip: !onWindows && "reads Windows paths" }, () => {
	for (const [id, pack] of packs) {
		it(`${id}: argv, cwd, exe and config files`, async () => {
			const old = (await import(`../../src/server/data/games/${id}.js`)).default.template;
			const extras = extrasFor(id);
			const dir = fs.mkdtempSync(path.join(os.tmpdir(), `pack-${id}-`));
			try {
				const layout = pack.install?.layout_root ?? "";
				const base = layout ? path.join(dir, ...layout.split("/")) : dir;
				const cwd = path.join(base, ...(pack.launch.cwd ? pack.launch.cwd.split("/") : []));
				fs.mkdirSync(cwd, { recursive: true });
				const exeName = pack.launch.windows?.exe ?? pack.launch.exe;
				fs.mkdirSync(path.dirname(path.join(cwd, exeName)), { recursive: true });
					fs.writeFileSync(path.join(cwd, exeName), "");
					if (!path.extname(exeName)) fs.writeFileSync(path.join(cwd, `${exeName}.exe`), "");
				const generated = (pack.field ?? []).filter((x) => x.generate).map((x) => x.key);
				for (const variant of [...VARIANTS, ...extras.variants]) {
					// A generated secret is random when left empty, so old and new cannot be byte-compared; skip those variants.
					if (generated.some((k) => !{ ...BASE, ...(extras.base ?? {}), ...variant }[k])) continue;
					const raw = { ...BASE, ...(extras.base ?? {}), ...variant, installDir: dir, steamCmdExe: "C:\\steamcmd\\steamcmd.exe", slug: "my-lab-server", instanceSlug: "my-lab-server" };
					const p = { ...raw, installLayoutRoot: old.installLayoutRoot, startScriptFilename: old.buildStartScriptFilename?.(raw) };
					const scriptPath = path.join(base, p.startScriptFilename);
					let oldThrew = null;
					try {
						// Opt-in ("validate": true in games/parity/<id>.json): the old resolveParams, not the script, is where this game refuses bad values.
						if (extras.validate) await old.resolveParams?.(raw);
						fs.writeFileSync(scriptPath, old.buildStartScript(p));
						old.buildConfigFile?.(p);
						old.buildExtraFiles?.(p);
					} catch (err) {
						oldThrew = err;
					}
					if (oldThrew) {
						assert.throws(() => buildLaunch(pack, resolveValues(pack, raw), "windows"), undefined, `old code rejects ${JSON.stringify(variant)} (${oldThrew.message}) but the pack accepts it`);
						continue;
					}
					const derived = deriveLaunch(scriptPath, { workingDir: dir });
					assert.ok(derived.ok, `old script not readable for ${JSON.stringify(variant)}: ${derived.reason}`);
					const want = derived.launch;
					const got = buildLaunch(pack, resolveValues(pack, raw), "windows");
					// A bare `java` in a pack is looked up like the .bat did, which finds java.exe.
					const gotExe = path.join(base, got.cwd, got.exe);
					assert.equal(path.normalize(path.extname(got.exe) ? gotExe : `${gotExe}.exe`).toLowerCase(), path.normalize(want.exe).toLowerCase(), "exe");
					assert.equal(path.normalize(path.join(base, got.cwd)).toLowerCase(), path.normalize(want.cwd).toLowerCase(), "cwd");
					assert.deepEqual(got.args, splitWindowsArgs(want.args.replace(/%%/g, "%")), `argv for ${JSON.stringify(variant)}`);
					const byPath = (a, b) => a.path.localeCompare(b.path);
					// Old config paths sit under installDir + installLayoutRoot, old extras under installDir; compare as install-relative.
					const norm = (x) => x.replace(/\\/g, "/");
					const join2 = (a, b) => (a ? `${a}/${b}` : b);
					const cfg = old.buildConfigFile?.(p);
					const wantFiles = [
						...(cfg ? [{ path: join2(norm(old.installLayoutRoot ?? ""), norm(cfg.relPath)), content: cfg.content }] : []),
						...(old.buildExtraFiles?.(p) ?? []).map((x) => ({ path: norm(x.relPath), content: x.content })),
					].sort(byPath);
					const gotFiles = buildConfigFiles(pack, resolveValues(pack, raw))
						.map((x) => ({ path: join2(layout, x.path), content: x.content }))
						.sort(byPath);
					assert.deepEqual(gotFiles, wantFiles, `config files for ${JSON.stringify(variant)}`);
				}
			} finally {
				fs.rmSync(dir, { recursive: true, force: true });
			}
		});
	}
});

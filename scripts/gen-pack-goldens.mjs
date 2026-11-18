// Writes rust/crates/gp-games/tests/golden/render.json: what the Node pack renderer (src/server/games/packs.js, packRuntime.js)
// produces for every pack in games/, for both OSes and several settings, so the Rust renderer can be held to the same bytes.
//   node scripts/gen-pack-goldens.mjs
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parse as parseToml } from "smol-toml";
import { validatePack, supportsOs, resolveValues, buildLaunch, buildConfigFiles, buildWarnings, buildEntryFields, buildStop, buildInstallSteps } from "../src/server/games/packs.js";
import { quoteArgv } from "../src/server/games/packRuntime.js";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const gamesDir = path.join(root, "games");
const out = path.join(root, "rust/crates/gp-games/tests/golden/render.json");

const BASE = { name: "Srv One", installDir: "INSTALL", slug: "srv-one", steamCmdExe: "STEAMCMD" };
const BS = String.fromCharCode(92);
const NASTY = `a b "q" ${BS} end${BS}`;

/** Settings for a pack: the defaults, then each kind of field pushed to an awkward value. Generated secrets are fixed so output is stable. */
function paramSets(pack) {
	const sets = { defaults: { ...BASE } };
	const typed = { ...BASE };
	const awkward = { ...BASE };
	const ports = { ...BASE };
	for (const f of pack.field ?? []) {
		if (f.generate) {
			typed[f.key] = "GENTOKEN1234567890";
			awkward[f.key] = "GENTOKEN1234567890";
			continue;
		}
		if (f.type === "int") (typed[f.key] = (f.min ?? 1) + 3), (awkward[f.key] = (f.max ?? 100) + 5);
		else if (f.type === "bool") (typed[f.key] = true), (awkward[f.key] = false);
		else if (f.type === "enum") (typed[f.key] = f.values.at(-1)), (awkward[f.key] = "not-a-value");
		else if (f.type === "ids") (typed[f.key] = "123, 456 https://steamcommunity.com/sharedfiles/filedetails/?id=789"), (awkward[f.key] = "123,123");
		else (typed[f.key] = "Plain Value 1"), (awkward[f.key] = NASTY);
	}
	for (const p of pack.port ?? []) (ports[p.key] = (p.default ?? 7000) + 11), (typed[p.key] = (p.default ?? 7000) + 1);
	sets.typed = typed;
	sets.awkward = awkward;
	sets.ports = { ...typed, ...ports };
	return sets;
}

const attempt = (fn) => {
	try {
		return fn();
	} catch (e) {
		return { error: e.message };
	}
};

const rendered = {};
for (const file of fs.readdirSync(gamesDir).filter((n) => n.endsWith(".toml")).sort()) {
	const pack = parseToml(fs.readFileSync(path.join(gamesDir, file), "utf8"));
	const problems = validatePack(pack);
	const entry = { problems, cases: {} };
	for (const os of ["windows", "linux"]) {
		if (problems.length || !supportsOs(pack, os)) continue;
		for (const [label, params] of Object.entries(paramSets(pack))) {
			entry.cases[`${os}/${label}`] = attempt(() => {
				const values = resolveValues(pack, params);
				const l = buildLaunch(pack, values, os);
				return {
					values,
					launch: { ...l, commandLine: quoteArgv(l.args) },
					configFiles: attempt(() => buildConfigFiles(pack, values)),
					warnings: buildWarnings(pack, values),
					entry: attempt(() => buildEntryFields(pack, values)),
					stop: buildStop(pack, values),
					steps: buildInstallSteps(pack, values),
				};
			});
		}
	}
	rendered[pack.game?.id ?? file] = entry;
}

// Invalid packs: one rich pack with one thing broken each time. The Rust validator must give the same list of problems.
const rich = parseToml(fs.readFileSync(path.join(gamesDir, "abiotic.toml"), "utf8"));
const clone = () => structuredClone(rich);
const mutations = {
	noGameId: (p) => delete p.game.id,
	badFieldType: (p) => (p.field[0].type = "wat"),
	duplicateFieldKey: (p) => p.field.push({ ...p.field[0] }),
	badKey: (p) => (p.field[0].key = "1bad key"),
	unknownPlaceholder: (p) => p.launch.args.push("{nope}"),
	badOsTable: (p) => (p.launch.beos = { exe: "x" }),
	absolutePath: (p) => (p.config_file = [{ path: "/etc/x", kind: "lines", lines: ["a"] }]),
	dotdotPath: (p) => (p.config_file = [{ path: "../x", kind: "lines", lines: ["a"] }]),
	badFilter: (p) => p.launch.args.push("{name|shout}"),
	noLaunch: (p) => delete p.launch,
	badSchema: (p) => (p.schema = 99),
	badPort: (p) => (p.port = [{ key: "port", label: "P", default: 70000 }]),
};
const invalid = {};
for (const [name, mutate] of Object.entries(mutations)) {
	const p = clone();
	attempt(() => mutate(p));
	invalid[name] = attempt(() => validatePack(p));
}

fs.writeFileSync(out, JSON.stringify({ base: BASE, rendered, invalid, richPack: "abiotic" }, null, 1) + "\n");
console.log(`wrote ${path.relative(root, out)}: ${Object.keys(rendered).length} packs, ${Object.keys(invalid).length} invalid cases, ${(fs.statSync(out).size / 1024).toFixed(0)} KB`);

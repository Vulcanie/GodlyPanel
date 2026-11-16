import assert from "node:assert/strict";
import test from "node:test";
import { parsePack } from "../../src/server/games/packs.js";
import { getPack, webInstallFromPack } from "../../src/server/games/packRuntime.js";

const HEAD = `schema = 1
[game]
id = "t"
name = "T"
type = "t"
method = "process"
`;
const LAUNCH = `
[launch]
exe = "x"
args = []
`;
const problems = (body) => {
	try {
		parsePack(HEAD + body + LAUNCH);
		return [];
	} catch (err) {
		return err.problems ?? [err.message];
	}
};

const strip = ({ resolve, ...rest }) => ({ ...rest, hasResolve: typeof resolve === "function" });

for (const id of ["minecraft-vanilla", "terraria-vanilla"]) {
	test(`${id}: pack webInstall equals the JS template's`, async () => {
		const old = (await import(`../../src/server/data/games/${id}.js`)).default.template;
		const got = webInstallFromPack(getPack(id));
		assert.deepEqual(strip(got), strip(old.webInstall));
		assert.equal(Boolean(getPack(id).game.requires_eula), Boolean(old.requiresEula));
	});
}

test("webInstallFromPack is null without [install.web]", () => {
	assert.equal(webInstallFromPack(parsePack(HEAD + LAUNCH)), null);
});

test("backup from_property: valid, and exclusive with path", () => {
	assert.deepEqual(problems(`[[backup]]\nfrom_property = { file = "a.properties", key = "level-name", default = "world" }\nlabel = "World"`), []);
	assert.ok(problems(`[[backup]]\npath = "x"\nfrom_property = { file = "a", key = "k", default = "d" }\nlabel = "W"`).length);
	assert.ok(problems(`[[backup]]\nfrom_property = { file = "../a", key = "k", default = "d" }\nlabel = "W"`).length);
});

test("[install.web] rejects an unknown resolver and a bad kind", () => {
	assert.ok(problems(`[install.web]\nresolver = "nope"\nversion = "1"\nlabel = "x"\nkind = "file"\nfile_name = "a.jar"`).length);
	assert.ok(problems(`[install.web]\nresolver = "mojangServerJar"\nversion = "1"\nlabel = "x"\nkind = "tar"`).length);
});

test("game.requires_eula must be a boolean", () => {
	assert.ok(problems("").length === 0);
	const bad = parsePackLoose(`requires_eula = "yes"`);
	assert.ok(bad.length);
});

test("port min/max: out-of-range throws, bounds must be ports", async () => {
	const { resolveValues } = await import("../../src/server/games/packs.js");
	const p = parsePack(`${HEAD}[[port]]\nkey = "port"\nlabel = "P"\ndefault = 25585\nproto = "tcp"\nmin = 1\nmax = 65534\n[launch]\nexe = "x"\nargs = []`);
	assert.equal(resolveValues(p, { port: 70 }).port, 70);
	assert.throws(() => resolveValues(p, { port: 0 }));
	assert.throws(() => resolveValues(p, { port: 65535 }));
	assert.ok(problems(`[[port]]\nkey = "port"\nlabel = "P"\ndefault = 25585\nproto = "tcp"\nmax = 70000`).length);
});

function parsePackLoose(extraGame) {
	try {
		parsePack(HEAD.replace('method = "process"', `method = "process"\n${extraGame}`));
		return [];
	} catch (err) {
		return err.problems ?? [err.message];
	}
}

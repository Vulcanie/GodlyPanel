import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import { getPack, planPack, quoteArg, quoteArgv } from "../../src/server/games/packRuntime.js";

// CommandLineToArgvW rules for the part after the program name.
function parseWindows(line) {
	const out = [];
	let cur = "";
	let has = false;
	let inQ = false;
	for (let i = 0; i < line.length; i += 1) {
		const c = line[i];
		if (c === "\\") {
			let n = 0;
			while (line[i] === "\\") (n += 1), (i += 1);
			if (line[i] === '"') {
				cur += "\\".repeat(Math.floor(n / 2));
				if (n % 2) cur += '"';
				else inQ = !inQ;
			} else {
				cur += "\\".repeat(n);
				i -= 1;
			}
			has = true;
		} else if (c === '"') {
			inQ = !inQ;
			has = true;
		} else if (/\s/.test(c) && !inQ) {
			if (has) out.push(cur);
			cur = "";
			has = false;
		} else {
			cur += c;
			has = true;
		}
	}
	if (has) out.push(cur);
	return out;
}

test("quoteArgv round-trips awkward arguments", () => {
	const argv = ["plain", "", "a b", 'say "hi"', "C:\\dir with space\\", "-Key=My Server", '-Key="x y"', "-Key=", "100%", "a&b|c", "\\\\x\\", "-n=a\\"];
	assert.deepEqual(parseWindows(quoteArgv(argv)), argv);
});

test("a -Key=value argument is quoted around the value only", () => {
	assert.equal(quoteArg("-SteamServerName=My Server"), '-SteamServerName="My Server"');
	assert.equal(quoteArg("-PORT=8950"), "-PORT=8950");
	assert.equal(quoteArg("a b"), '"a b"');
});

test("planPack gives absolute exe and cwd, a command-line string and secret info", () => {
	const pack = getPack("abiotic");
	assert.ok(pack);
	const root = path.join("C:", "servers", "ab one");
	const plan = planPack(pack, { name: "S", sessionName: "My Server", port: 8950, queryPort: 8952, maxPlayers: 4, adminPassword: "pw" }, { installRoot: root, os: "windows" });
	assert.equal(plan.launch.exe, path.join(root, "AbioticFactor", "Binaries", "Win64", "AbioticFactorServer-Win64-Shipping.exe"));
	assert.equal(plan.launch.cwd, path.join(root, "AbioticFactor", "Binaries", "Win64"));
	assert.ok(plan.launch.args.includes('-SteamServerName="My Server"'));
	assert.ok(plan.launch.args.includes("-MaxServerPlayers=4"));
	assert.ok(plan.launch.args.endsWith("-AdminPassword=pw"));
	assert.deepEqual(parseWindows(plan.launch.args), plan.launch.argv);
	assert.deepEqual(plan.secretsPending, []);
});

test("a generate field with no typed value is reported as pending", () => {
	const pack = [...["soulmask", "humanitz", "palworld", "ark"]].map(getPack).find((p) => p?.field?.some((f) => f.generate));
	assert.ok(pack, "some pack has a generate field");
	const plan = planPack(pack, { name: "S" }, { installRoot: "C:\\x", os: "windows" });
	assert.ok(plan.secretsPending.length > 0);
});

test("every pack plans a launch on Windows with its defaults", () => {
	for (const id of ["abiotic", "killingfloor", "wreckfest", "soulmask"]) {
		const pack = getPack(id);
		const plan = planPack(pack, { name: "Test", sessionName: "Test", port: undefined }, { installRoot: "C:\\x", os: "windows" });
		assert.ok(plan.launch.exe.startsWith("C:\\x"), id);
	}
});

test("[stop] gives the telnet port and save command, and is validated", async () => {
	const { validatePack, buildStop, parsePack } = await import("../../src/server/games/packs.js");
	for (const [id, port, cmd] of [["empyrion", 30004, "saveandexit 0"], ["soulmask", 18888, "saveworld 1"]]) {
		const plan = planPack(getPack(id), { name: "S" }, { installRoot: "C:\\x", os: "windows" });
		assert.deepEqual(plan.stop, { telnetPort: port, telnetSaveCommand: cmd }, id);
	}
	assert.equal(planPack(getPack("abiotic"), { name: "S" }, { installRoot: "C:\\x", os: "windows" }).stop, null);
	const base = structuredClone(getPack("soulmask"));
	assert.deepEqual(validatePack(base), []);
	assert.ok(validatePack({ ...base, stop: { telnet_port: "nope", telnet_command: "x" } }).some((m) => /telnet_port/.test(m)));
	assert.ok(validatePack({ ...base, stop: { telnet_port: "echoPort", telnet_command: "a\nb" } }).some((m) => /telnet_command/.test(m)));
	assert.equal(buildStop(base, { echoPort: "abc" }), null);
});

test("a bare command (java) is resolved from PATH, not joined into the install folder", () => {
	const pack = getPack("minecraft-vanilla");
	const installRoot = path.join("C:", "x", "mc");
	const plan = planPack(pack, { name: "S" }, { installRoot, os: process.platform === "win32" ? "windows" : "linux" });
	assert.ok(!plan.launch.exe.startsWith(installRoot), plan.launch.exe);
	assert.match(path.basename(plan.launch.exe).toLowerCase(), /^java(\.exe)?$/);
	// A different OS than the one running keeps the bare name for the target machine to resolve.
	const other = planPack(pack, { name: "S" }, { installRoot, os: process.platform === "win32" ? "linux" : "windows" });
	assert.equal(other.launch.exe, "java");
});

import { test, describe } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { forPlatform, describePlatform, setPlatformForTests } from "../../src/server/platform/index.js";
import { linux, tokenizeArgs, parseStat, parseListenInodes } from "../../src/server/platform/linux.js";
import { packModuleFor } from "../../src/server/games/packTemplate.js";
import { supportsOs, buildLaunch, resolveValues } from "../../src/server/games/packs.js";
import { getPack } from "../../src/server/games/packRuntime.js";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

describe("platform selection", () => {
	test("forPlatform picks the implementation by Node's name", () => {
		assert.equal(forPlatform("win32").id, "windows");
		assert.equal(forPlatform("linux").id, "linux");
		assert.equal(forPlatform("darwin").id, "linux"); // POSIX fallback
	});

	test("describePlatform reports the feature flags the UI reads", () => {
		setPlatformForTests("linux");
		try {
			const d = describePlatform();
			assert.equal(d.id, "linux");
			assert.equal(d.features.windowControl, false);
			assert.equal(d.features.firewallRules, false);
			assert.equal(d.features.selfUpdate, false);
		} finally {
			setPlatformForTests(null);
		}
		setPlatformForTests("win32");
		try {
			assert.equal(describePlatform().features.windowControl, true);
		} finally {
			setPlatformForTests(null);
		}
	});
});

describe("linux helpers", () => {
	test("tokenizeArgs honours quotes", () => {
		assert.deepEqual(tokenizeArgs(`-a "b c" 'd e' f""g`), ["-a", "b c", "d e", "fg"]);
		assert.deepEqual(tokenizeArgs(""), []);
		assert.deepEqual(tokenizeArgs(`""`), [""]);
	});

	test("parseStat copes with spaces and parentheses in the process name", () => {
		const line = "123 (my (odd) name) S 1 123 123 0 -1 4194560 100 0 0 0 7 5 0 0 20 0 1 0 100 1000 50 0";
		const s = parseStat(line);
		assert.equal(s.state, "S");
		assert.equal(s.ppid, 1);
		assert.equal(s.pgrp, 123);
		assert.equal(s.ticks, 12);
		assert.equal(parseStat("garbage"), null);
	});

	test("parseListenInodes keeps only listening sockets", () => {
		const text = [
			"  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode",
			"   0: 00000000:6B6C 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 11111 1 0 100 0 0 10 0",
			"   1: 0100007F:1F90 0100007F:D000 01 00000000:00000000 00:00000000 00000000  1000        0 22222 1 0 100 0 0 10 0",
		].join("\n");
		assert.deepEqual(parseListenInodes(text), [{ port: 0x6b6c, inode: "11111" }]);
	});

	test("firewallAdvice only suggests commands for valid ports", () => {
		const a = linux.firewallAdvice([{ port: 25565, protocol: "TCP" }, { port: 0, protocol: "TCP" }, { port: 99999, protocol: "UDP" }, { port: 7777, protocol: "ICMP" }]);
		assert.ok(["ufw", "firewalld", "nftables", "none"].includes(a.tool));
		for (const c of a.commands) assert.match(c, /25565/);
		assert.ok(!a.commands.some((c) => /99999|7777/.test(c)));
	});

	test("spawnServer accepts an argv array or an args string", { skip: process.platform === "win32" && "needs a POSIX system" }, async () => {
		const out = await new Promise((resolve) => {
			const { child } = linux.spawnServer({ launch: { exe: "/bin/sh", args: `-c "exit 3"` }, fd: "ignore", cwd: root, env: process.env });
			child.on("exit", (code) => resolve(code));
		});
		assert.equal(out, 3);
	});
});

describe("linux pack launch", () => {
	test("supportsOs: shared programs and [launch.linux] qualify, .exe-only packs do not", () => {
		assert.equal(supportsOs(getPack("minecraft-vanilla"), "linux"), true);
		assert.equal(supportsOs(getPack("terraria-vanilla"), "linux"), false);
		assert.equal(supportsOs(getPack("garrysmod"), "linux"), false);
		assert.equal(supportsOs(getPack("garrysmod"), "windows"), true);
	});

	test("minecraft launches java with forward-slash paths on Linux", () => {
		const pack = getPack("minecraft-vanilla");
		const values = resolveValues(pack, { name: "x", port: 25565, maxMemoryGB: 2, installDir: "/srv/x" });
		const l = buildLaunch(pack, values, "linux");
		assert.equal(l.exe, "java");
		assert.ok(l.args.includes("/srv/x/server.jar"));
	});

	test("the start script is a POSIX shell script on Linux", () => {
		setPlatformForTests("linux");
		try {
			const mod = packModuleFor("minecraft-vanilla");
			assert.match(mod.template.buildStartScriptFilename(), /\.sh$/);
			const script = mod.template.buildStartScript({ name: "x", port: 25565, maxMemoryGB: 2, installDir: "/srv/x" });
			assert.ok(script.startsWith("#!/bin/sh\n"));
			assert.match(script, /exec 'java' '-Xmx2G' '-jar' '\/srv\/x\/server\.jar' '--nogui'/);
		} finally {
			setPlatformForTests(null);
		}
	});
});

describe("platform boundary", () => {
	test("no source file outside platform/ checks process.platform", () => {
		const offenders = [];
		const walk = (dir) => {
			for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
				const p = path.join(dir, e.name);
				if (e.isDirectory()) {
					if (p === path.join(root, "src", "server", "platform")) continue;
					walk(p);
				} else if (/\.(js|mjs|cjs)$/.test(e.name) && /process\.platform/.test(fs.readFileSync(p, "utf8"))) offenders.push(path.relative(root, p));
			}
		};
		walk(path.join(root, "src"));
		assert.deepEqual(offenders, []);
	});
});

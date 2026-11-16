import { describe, it } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { runInstallSteps } from "../../src/server/games/packInstall.js";

// The install step runner: copy_if_missing and ini_set against a temp install folder, plus the refusals.

function withRoot(fn) {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "packinstall-"));
	return Promise.resolve()
		.then(() => fn(root))
		.finally(() => fs.rmSync(root, { recursive: true, force: true }));
}

function write(root, rel, text) {
	const full = path.join(root, rel);
	fs.mkdirSync(path.dirname(full), { recursive: true });
	fs.writeFileSync(full, text, "utf8");
}

const read = (root, rel) => fs.readFileSync(path.join(root, rel), "utf8");

describe("copy_if_missing", () => {
	it("copies the source to the target, creating folders", () =>
		withRoot(async (root) => {
			write(root, "pack/a.txt", "hello");
			const lines = await runInstallSteps([{ type: "copy_if_missing", from: "pack/a.txt", to: "game/deep/a.txt" }], root);
			assert.equal(read(root, "game/deep/a.txt"), "hello");
			assert.deepEqual(lines, ["Copied pack/a.txt to game/deep/a.txt"]);
		}));

	it("skips when the target already exists and leaves it unchanged", () =>
		withRoot(async (root) => {
			write(root, "pack/a.txt", "theirs");
			write(root, "game/a.txt", "mine");
			const lines = await runInstallSteps([{ type: "copy_if_missing", from: "pack/a.txt", to: "game/a.txt" }], root);
			assert.equal(read(root, "game/a.txt"), "mine");
			assert.deepEqual(lines, []);
		}));

	it("does not throw when the source is missing and logs why", () =>
		withRoot(async (root) => {
			const lines = await runInstallSteps([{ type: "copy_if_missing", from: "nope.txt", to: "x.txt" }], root);
			assert.equal(fs.existsSync(path.join(root, "x.txt")), false);
			assert.equal(lines.length, 1);
			assert.match(lines[0], /^\(Couldn't copy nope\.txt: .+\. The game uses its built-in copy\.\)$/);
		}));

	it("copies a whole folder, and a guard path decides whether to copy", () =>
		withRoot(async (root) => {
			write(root, "dist/Creative/wurm.ini", "ini");
			write(root, "dist/Creative/db/x.db", "db");
			const step = { type: "copy_if_missing", from: "dist/Creative", to: "Creative", guard: "Creative/wurm.ini" };
			// A world folder that exists without its wurm.ini still gets the template.
			fs.mkdirSync(path.join(root, "Creative"));
			const lines = await runInstallSteps([step], root);
			assert.equal(read(root, "Creative/wurm.ini"), "ini");
			assert.equal(read(root, "Creative/db/x.db"), "db");
			assert.deepEqual(lines, ["Copied dist/Creative to Creative"]);
			write(root, "Creative/wurm.ini", "mine");
			assert.deepEqual(await runInstallSteps([step], root), []);
			assert.equal(read(root, "Creative/wurm.ini"), "mine");
		}));

	it("refuses a path that escapes the install folder", () =>
		withRoot(async (root) => {
			write(root, "pack/a.txt", "x");
			await assert.rejects(
				runInstallSteps([{ type: "copy_if_missing", from: "pack/a.txt", to: "../x" }], root),
				/outside the install folder/,
			);
			await assert.rejects(
				runInstallSteps([{ type: "copy_if_missing", from: "../x", to: "a.txt" }], root),
				/outside the install folder/,
			);
		}));
});

describe("ini_set", () => {
	it("replaces an existing key, keeps other lines and CRLF", () =>
		withRoot(async (root) => {
			write(root, "Config/s.ini", "; header\r\n[Server]\r\nName=Old\r\nPort=1\r\n\r\n[Other]\r\nName=keep\r\n");
			await runInstallSteps(
				[{ type: "ini_set", path: "Config/s.ini", section: "Server", set: { Name: "New" } }],
				root,
			);
			assert.equal(read(root, "Config/s.ini"), "; header\r\n[Server]\r\nName=New\r\nPort=1\r\n\r\n[Other]\r\nName=keep\r\n");
		}));

	it("appends a missing key after the last non-blank line of its section", () =>
		withRoot(async (root) => {
			write(root, "s.ini", "[Server]\nName=A\nPort=1\n\n[Other]\nX=1\n");
			await runInstallSteps([{ type: "ini_set", path: "s.ini", section: "Server", set: { Hint: "yes" } }], root);
			assert.equal(read(root, "s.ini"), "[Server]\nName=A\nPort=1\nHint=yes\n\n[Other]\nX=1\n");
		}));

	it("appends a missing section with a blank line before it", () =>
		withRoot(async (root) => {
			write(root, "s.ini", "[Other]\nX=1\n");
			await runInstallSteps([{ type: "ini_set", path: "s.ini", section: "Server", set: { Name: "B" } }], root);
			assert.equal(read(root, "s.ini"), "[Other]\nX=1\n\n[Server]\nName=B\n");
		}));

	it("keeps an LF file LF", () =>
		withRoot(async (root) => {
			write(root, "s.ini", "[Server]\nName=A\n");
			await runInstallSteps([{ type: "ini_set", path: "s.ini", section: "Server", set: { Name: "B" } }], root);
			const text = read(root, "s.ini");
			assert.equal(text, "[Server]\nName=B\n");
			assert.equal(text.includes("\r"), false);
		}));

	it("skips a missing file and logs it, without creating the file", () =>
		withRoot(async (root) => {
			const lines = await runInstallSteps(
				[{ type: "ini_set", path: "Config/none.ini", section: "Server", set: { Name: "B" } }],
				root,
			);
			assert.deepEqual(lines, ["(Config/none.ini isn't there yet, skipping its settings.)"]);
			assert.equal(fs.existsSync(path.join(root, "Config/none.ini")), false);
		}));

	it("matches section and key names case-insensitively, keeping the file's key spelling", () =>
		withRoot(async (root) => {
			write(root, "s.ini", "[SERVER]\r\nname=A\r\n");
			await runInstallSteps([{ type: "ini_set", path: "s.ini", section: "server", set: { Name: "B" } }], root);
			assert.equal(read(root, "s.ini"), "[SERVER]\r\nname=B\r\n");
		}));

	it("refuses a path that escapes the install folder", () =>
		withRoot(async (root) => {
			await assert.rejects(
				runInstallSteps([{ type: "ini_set", path: "../x.ini", section: "S", set: { a: "1" } }], root),
				/outside the install folder/,
			);
		}));
});

describe("line_set", () => {
	const CRLF = String.fromCharCode(13, 10);
	const step = (extra = {}) => ({ type: "line_set", path: "cfg/Server.cfg", set: { ServerName: '"Mine"', MaxPlayers: "50" }, ...extra });

	it("replaces the lines that start with the key and keeps the rest", () =>
		withRoot(async (root) => {
			write(root, "cfg/Server.cfg", ["// note", 'ServerName="Old"', "ShouldAdvertise=true", "MaxPlayers=80", ""].join(CRLF));
			const lines = await runInstallSteps([step()], root);
			assert.equal(read(root, "cfg/Server.cfg"), ["// note", 'ServerName="Mine"', "ShouldAdvertise=true", "MaxPlayers=50", ""].join(CRLF));
			assert.deepEqual(lines, ["Updated cfg/Server.cfg."]);
		}));

	it("adds a missing key at the end with the file's line ending, even without a final newline", () =>
		withRoot(async (root) => {
			write(root, "cfg/Server.cfg", ["A=1", "MaxPlayers=80"].join(CRLF));
			await runInstallSteps([step()], root);
			assert.equal(read(root, "cfg/Server.cfg"), ["A=1", "MaxPlayers=50", 'ServerName="Mine"', ""].join(CRLF));
		}));

	it("keeps LF files LF and leaves a commented-out copy alone", () =>
		withRoot(async (root) => {
			write(root, "cfg/Server.cfg", "//MaxPlayers=10\nMaxPlayers=80\n");
			await runInstallSteps([step({ set: { MaxPlayers: "50" } })], root);
			const text = read(root, "cfg/Server.cfg");
			assert.equal(text, "//MaxPlayers=10\nMaxPlayers=50\n");
			assert.equal(text.includes(String.fromCharCode(13)), false);
		}));

	it("does not write when nothing changes", () =>
		withRoot(async (root) => {
			write(root, "cfg/Server.cfg", 'ServerName="Mine"\nMaxPlayers=50\n');
			const lines = await runInstallSteps([step()], root);
			assert.deepEqual(lines, []);
		}));

	it("makes the file from `create` when it is missing", () =>
		withRoot(async (root) => {
			const lines = await runInstallSteps([step({ create: ["// hi", 'ServerName="Mine"'] })], root);
			assert.equal(read(root, "cfg/Server.cfg"), ["// hi", 'ServerName="Mine"', ""].join(CRLF));
			assert.deepEqual(lines, ["Made cfg/Server.cfg."]);
		}));

	it("skips a missing file that has no `create`", () =>
		withRoot(async (root) => {
			const lines = await runInstallSteps([step()], root);
			assert.deepEqual(lines, ["(cfg/Server.cfg isn't there yet, skipping its settings.)"]);
			assert.equal(fs.existsSync(path.join(root, "cfg/Server.cfg")), false);
		}));

	it("refuses a path that escapes the install folder", () =>
		withRoot(async (root) => {
			await assert.rejects(runInstallSteps([step({ path: "../x.cfg" })], root), /outside the install folder/);
		}));
});

describe("other steps", () => {
	it("logs web_install as not run yet", () =>
		withRoot(async (root) => {
			const lines = await runInstallSteps([{ type: "web_install", resolver: "r", file_name: "f" }], root);
			assert.deepEqual(lines, ["(web_install is not run by this step runner yet.)"]);
		}));

	it("throws on an unknown step type", () =>
		withRoot(async (root) => {
			await assert.rejects(runInstallSteps([{ type: "bogus" }], root), /Unknown install step type: bogus/);
		}));
});

describe("workshop_download", () => {
	const VPK = Buffer.from([0x34, 0x12, 0xaa, 0x55, 1, 2, 3]);
	const exe = "steamcmd.exe";

	// A stand-in for SteamCMD: writes what a download would leave under the +force_install_dir it was given.
	function fake(files) {
		const calls = [];
		const runSteamCmd = async (_exe, args) => {
			calls.push(args);
			const dir = args[args.indexOf("+force_install_dir") + 1];
			for (const [rel, data] of Object.entries(files)) {
				const full = path.join(dir, "steamapps", "workshop", "content", "550", rel);
				fs.mkdirSync(path.dirname(full), { recursive: true });
				fs.writeFileSync(full, data);
			}
			return { output: "", error: null };
		};
		return { runSteamCmd, calls };
	}
	const vpkStep = { type: "workshop_download", app_id: "550", ids: "111,222", to: "l4d2/addons", layout: "vpk", expect: [], note: "Remember the note." };

	it("vpk layout copies packages that start with the VPK magic and warns for an item with none", () =>
		withRoot(async (root) => {
			const { runSteamCmd, calls } = fake({ "111/a_legacy.bin": VPK, "111/readme.txt": "x" });
			const warnings = [];
			await runInstallSteps([vpkStep], root, { steamCmdExe: exe, runSteamCmd, warn: (w) => warnings.push(w) });
			assert.deepEqual(calls[0].slice(2), ["+login", "anonymous", "+workshop_download_item", "550", "111", "+workshop_download_item", "550", "222", "+quit"]);
			assert.deepEqual(fs.readFileSync(path.join(root, "l4d2/addons/111.vpk")), VPK);
			assert.ok(!fs.existsSync(path.join(root, "l4d2/addons/222.vpk")));
			assert.equal(warnings.length, 2);
			assert.match(warnings[0], /item 222 was not added/);
			assert.equal(warnings[1], "Remember the note.");
		}));

	it("vpk layout ignores a .bin that is not a package", () =>
		withRoot(async (root) => {
			const { runSteamCmd } = fake({ "111/x.bin": "not a vpk" });
			const warnings = [];
			await runInstallSteps([{ ...vpkStep, ids: "111" }], root, { steamCmdExe: exe, runSteamCmd, warn: (w) => warnings.push(w) });
			assert.ok(!fs.existsSync(path.join(root, "l4d2/addons/111.vpk")));
			assert.match(warnings[0], /item 111 was not added/);
			assert.equal(warnings.length, 1, "no note when nothing was installed");
		}));

	it("folder layout moves each item, warns when expected names are missing, and cleans up", () =>
		withRoot(async (root) => {
			const { runSteamCmd, calls } = fake({ "7/Content/a.pak": "x", "8/Deep/Content/a.pak": "x" });
			const step = { type: "workshop_download", app_id: "550", ids: "7,8", to: "mods", layout: "folder", expect: ["Content", "*.uplugin"], note: "" };
			const warnings = [];
			await runInstallSteps([step], root, { steamCmdExe: exe, runSteamCmd, warn: (w) => warnings.push(w) });
			assert.equal(calls.length, 2, "one SteamCMD call per item");
			assert.ok(fs.existsSync(path.join(root, "mods/7/Content/a.pak")));
			assert.ok(fs.existsSync(path.join(root, "mods/8/Deep/Content/a.pak")));
			assert.equal(warnings.length, 1);
			assert.match(warnings[0], /mods\/8/);
			assert.ok(!fs.existsSync(path.join(root, "steamapps/workshop")));
		}));

	it("does nothing for no ids, and warns when SteamCMD is unknown", () =>
		withRoot(async (root) => {
			const warnings = [];
			let ran = false;
			const runSteamCmd = async () => ((ran = true), { output: "" });
			await runInstallSteps([{ ...vpkStep, ids: "" }], root, { steamCmdExe: exe, runSteamCmd, warn: (w) => warnings.push(w) });
			assert.equal(ran, false);
			assert.deepEqual(warnings, []);
			await runInstallSteps([vpkStep], root, { warn: (w) => warnings.push(w) });
			assert.match(warnings[0], /SteamCMD/);
		}));

	it("refuses a destination outside the install folder", () =>
		withRoot(async (root) => {
			await assert.rejects(runInstallSteps([{ ...vpkStep, to: "../x" }], root, { steamCmdExe: exe, runSteamCmd: async () => ({ output: "" }) }), /outside the install folder/);
		}));
});

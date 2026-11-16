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

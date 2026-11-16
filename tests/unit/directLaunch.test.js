import { describe, it } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { isDirectLaunch, directLaunchArgs } from "../../src/server/services/directLaunch.js";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const server = { launch: { fromPack: true, exe: "C:/g/srv.exe", args: '-a "b c"', cwd: "C:/g" } };

describe("direct launch (pack games)", () => {
	it("applies only to pack launches on Windows", () => {
		assert.equal(isDirectLaunch(server, "win32"), true);
		assert.equal(isDirectLaunch(server, "linux"), false);
		assert.equal(isDirectLaunch({ launch: { exe: "C:/g/srv.exe" } }, "win32"), false);
		assert.equal(isDirectLaunch({}, "win32"), false);
	});

	it("passes program, folder and argument line as separate parameters", () => {
		const a = directLaunchArgs(server, "hidden");
		const get = (k) => a[a.indexOf(k) + 1];
		assert.equal(get("-FilePath"), "C:/g/srv.exe");
		assert.equal(get("-WorkingDir"), "C:/g");
		assert.equal(get("-ArgLine"), '-a "b c"');
		assert.equal(get("-WindowStyle"), "Hidden");
		assert.equal(directLaunchArgs(server, "minimized")[a.indexOf("-WindowStyle") + 1], "Minimized");
	});

	it("never goes through cmd or a .bat", () => {
		const text = fs.readFileSync(path.join(root, "resources/scripts/launch-direct.ps1"), "utf8");
		assert.doesNotMatch(text.replace(/^#.*$/gm, ""), /cmd(\.exe)?|\.bat/i);
		assert.ok(!directLaunchArgs(server, "hidden").some((x) => /\.bat$/i.test(x)));
	});

	it("the creation hook marks pack launches", () => {
		const text = fs.readFileSync(path.join(root, "src/server/services/serverCreationService.js"), "utf8");
		assert.match(text, /fromPack\.fromPack = true/);
	});
});

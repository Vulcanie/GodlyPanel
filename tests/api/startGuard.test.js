import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { spawn } from "node:child_process";
import { startInstance, serverEntry, freePort } from "../helpers/instance.js";

// Start must look for the server's program itself. A status can read offline while the program runs: the game is still
// loading, its RCON is closed, the panel has only just started, or the last poll couldn't list what is running.

// The stand-in is this node running a script from the server's folder, which is how a Java server is recognised too. That
// works on every system without copying node.
const image = path.basename(fs.realpathSync(process.execPath));

describe("start guard", () => {
	let panel;
	let game;

	before(async () => {
		const closedPort = await freePort();
		let dir;
		panel = await startInstance({
			prepare: (folder) => {
				dir = path.join(folder, "srv");
				fs.mkdirSync(dir, { recursive: true });
				fs.writeFileSync(path.join(dir, "game.cjs"), "setInterval(() => {}, 1000);\n");
				game = spawn(process.execPath, [path.join(dir, "game.cjs")], { stdio: "ignore", windowsHide: true });
				fs.writeFileSync(path.join(dir, "start.bat"), "@echo off\r\n");
			},
			servers: (folder) => [serverEntry(path.join(folder, "srv"), { name: "Silent", method: "rcon", rconPort: closedPort, rconPassword: "x", processName: image, startScriptPath: path.join(folder, "srv", "start.bat") })],
		});
	});
	after(() => {
		game?.kill();
		return panel.stop();
	});

	it("refuses to start a server whose program is running, even when its status reads offline", async () => {
		assert.notEqual((await panel.api.get("/api/status")).json.Silent?.online, true);
		const r = await panel.api.post("/api/control/Silent/start");
		assert.equal(r.status, 409, JSON.stringify(r.json));
		assert.match(r.json.error, /already running/);
	});

	// Start says it is running, so Restart must not answer that it isn't.
	it("restarts that server when asked", async () => {
		const r = await panel.api.post("/api/control/Silent/restart");
		assert.equal(r.status, 200, JSON.stringify(r.json));
	});
});

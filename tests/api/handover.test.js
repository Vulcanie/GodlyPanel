import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { startInstance, freePort, sleep } from "../helpers/instance.js";
import { execFileSync } from "node:child_process";
import { makeFakeGame, killFakeGames } from "../helpers/fakeGame.js";
import { pidsUnder } from "../helpers/winshim/procs.mjs";

// ADR-012: the daemon owns the process engine, and restarting it must not touch the games. Only meaningful when it does own it
// (GP_TARGET=rust GP_PROCESS_OWNER=rust); otherwise there is no daemon to restart.
const owned = process.env.GP_TARGET === "rust" && process.env.GP_PROCESS_OWNER === "rust";

async function until(check, { timeoutMs = 60_000, everyMs = 500 } = {}) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		const value = await check();
		if (value) return value;
		await sleep(everyMs);
	}
	return check();
}

describe("restarting the daemon leaves the games alone", { skip: !owned && "needs GP_TARGET=rust and GP_PROCESS_OWNER=rust" }, () => {
	let panel;
	let api;
	let folder;
	// The processes running from the game's folder (a script launch records no pid, so this is how a second copy would show).
	const gamePids = () => {
		if (process.platform !== "win32") return pidsUnder(folder).sort();
		const out = execFileSync("powershell", ["-NoProfile", "-Command", `@(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -like '${folder}\*' }) | ForEach-Object { $_.ProcessId }`], { encoding: "utf8" });
		return out.split(/s+/).filter(Boolean).map(Number).sort();
	};
	const online = async () => (await api.get("/api/status")).json["Fake One"]?.online === true;

	before(async () => {
		const rconPort = await freePort();
		panel = await startInstance({
			servers: (dir) => {
				folder = path.join(dir, "fake1");
				return [makeFakeGame(folder, { name: "Fake One", rconPort, exe: "gp-fake-handover.exe" })];
			},
		});
		api = panel.api;
	});
	after(async () => {
		killFakeGames(folder);
		await panel.stop();
	});

	it("keeps the same game process through a daemon restart", async () => {
		assert.equal((await api.post("/api/control/Fake%20One/start")).status, 200);
		assert.equal(await until(online), true, "online before");
		const before = gamePids();
		assert.equal(before.length, 1, "one game process");

		await panel.restartDaemon();

		assert.equal(await until(online), true, "online after the daemon came back");
		assert.deepEqual(gamePids(), before, "the same process, not a second copy");
		const again = await api.post("/api/control/Fake%20One/start");
		assert.equal(again.status, 409, "adopted, so a start is refused as already running");
	});

	it("finds a running game again when its record is lost", async () => {
		const before = gamePids();
		fs.rmSync(path.join(panel.dir, "state", "server-pids.json"), { force: true });
		await panel.restartDaemon();
		assert.equal(await until(online), true, "found by looking in the server's folder");
		assert.deepEqual(gamePids(), before, "and nothing was started beside it");
	});

	it("still stops it afterwards", async () => {
		assert.equal((await api.post("/api/control/Fake%20One/stop")).status, 200);
		assert.equal(await until(async () => !(await online()), { timeoutMs: 90_000 }), true);
	});
});

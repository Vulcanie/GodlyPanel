import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { freePort, sleep, until, startInstance } from "../helpers/instance.js";
import { makeFakeGame, killFakeGames } from "../helpers/fakeGame.js";

// A backup that never reaches an off-site destination (it is unreachable, full, its key was revoked) is easy to miss: the backup
// itself succeeded. checkDestinations() warns when one is overdue, once, then daily while it lasts, and says when it is caught up.
// The daemon checks against the real clock, so a day passing is simulated the way it would be seen on disk: the backup's record is
// dated back, and the alert's time of day is moved back, in the panel's own files under panel.dir.

const HOUR = 3600_000;

/** Every file under `dir` with this name. */
function findFiles(dir, name) {
	const found = [];
	for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
		const full = path.join(dir, entry.name);
		if (entry.isDirectory()) found.push(...findFiles(full, name));
		else if (entry.name === name) found.push(full);
	}
	return found;
}

describe("warning about a destination that is behind", () => {
	let panel;
	let api;
	let folder;
	let broken;
	let hook;
	let hookCalls;
	let dest;
	let backupId;
	const base = "/api/server/Fake%20Alerts";

	const events = async (type) => (await api.get("/api/activity?limit=200")).json.filter((e) => e.type === type);
	const check = async () => (await api.post("/api/settings/backup-destinations/check", {})).json.behind;
	// Dates the backup's record back, so it is the given number of hours old.
	const ageBackupTo = (hours) => {
		const [record] = findFiles(panel.dir, `${backupId}.json`);
		const json = JSON.parse(fs.readFileSync(record, "utf8"));
		json.createdAt = new Date(Date.now() - hours * HOUR).toISOString();
		fs.writeFileSync(record, JSON.stringify(json, null, 2));
	};
	// Moves the time the destination's last alert was made back, as if that was `hours` ago.
	const alertWasMadeHoursAgo = (hours) => {
		const [file] = findFiles(panel.dir, "backup-destination-alerts.json");
		const alerts = JSON.parse(fs.readFileSync(file, "utf8"));
		for (const id of Object.keys(alerts)) alerts[id].at = Date.now() - hours * HOUR;
		fs.writeFileSync(file, JSON.stringify(alerts));
	};
	const setStaleHours = (hours) => api.put("/api/settings", { notifications: { destinationStaleHours: hours } });

	before(async () => {
		hookCalls = [];
		hook = http.createServer((req, res) => {
			let body = "";
			req.on("data", (c) => (body += c));
			req.on("end", () => {
				hookCalls.push(JSON.parse(body));
				res.end("ok");
			});
		});
		await new Promise((r) => hook.listen(0, "127.0.0.1", r));

		const rconPort = await freePort();
		panel = await startInstance({
			servers: (dir) => {
				folder = path.join(dir, "fake-alerts");
				return [makeFakeGame(folder, { name: "Fake Alerts", rconPort, exe: "gp-fake-alerts.exe" })];
			},
		});
		api = panel.api;
		broken = path.join(panel.dir, "shelf");
		assert.equal((await api.put("/api/settings/secrets", { alertWebhookUrl: `http://127.0.0.1:${hook.address().port}/` })).status, 200);

		// A destination that can't work: its "folder" is a file.
		fs.writeFileSync(broken, "not a folder");
		const made = await api.post("/api/settings/backup-destinations", { type: "folder", name: "Shelf", folder: { path: broken } });
		assert.equal(made.status, 201, JSON.stringify(made.json));
		dest = made.json;

		await sleep(1100);
		assert.equal((await api.post(`${base}/backups`, {})).status, 202);
		await until(async () => !(await api.get("/api/operations")).json["Fake Alerts"]);
		const backups = (await api.get(`${base}/backups`)).json.backups;
		assert.equal(backups.length, 1, "a backup exists");
		backupId = backups[0].id;
		const retried = await api.post("/api/settings/backup-destinations/retry", {});
		assert.ok(retried.json.tried >= 1 && retried.json.copied === 0, `the copy fails: ${JSON.stringify(retried.json)}`);
	});
	after(async () => {
		killFakeGames(folder);
		await panel.stop();
		await new Promise((r) => hook.close(r));
	});

	it("says nothing while a backup is still new", async () => {
		assert.deepEqual(await check(), []);
		assert.equal((await events("backup.destination_stale")).length, 0);
	});

	it("says nothing at all when the warning is turned off", async () => {
		ageBackupTo(100);
		assert.equal((await setStaleHours(0)).status, 200);
		try {
			assert.deepEqual(await check(), []);
			assert.equal((await events("backup.destination_stale")).length, 0);
		} finally {
			assert.equal((await setStaleHours(24)).status, 200);
		}
	});

	it("warns once the backup is overdue, saying which destination and why", async () => {
		ageBackupTo(25);
		const behind = await check();
		assert.equal(behind.length, 1);
		assert.equal(behind[0].destination, "Shelf");
		assert.equal(behind[0].behind, 1);
		const [warning] = await events("backup.destination_stale");
		assert.match(warning.message, /Shelf/);
		assert.match(warning.message, /1 backup hasn't reached/);
		assert.match(warning.message, /Last error/);
	});

	it("sends it to the alert webhook, without the person having picked the event", async () => {
		assert.equal(await until(() => hookCalls.some((c) => c.event === "backup.destination_stale"), { timeoutMs: 10_000 }), true);
		assert.match(hookCalls.find((c) => c.event === "backup.destination_stale").content, /Shelf/);
	});

	it("does not repeat itself on the next check", async () => {
		await check();
		assert.equal((await events("backup.destination_stale")).length, 1);
	});

	it("reminds once a day while it lasts", async () => {
		alertWasMadeHoursAgo(25);
		await check();
		assert.equal((await events("backup.destination_stale")).length, 2);
	});

	it("says when it has caught up, once", async () => {
		fs.rmSync(broken);
		fs.mkdirSync(broken);
		const retried = await api.post("/api/settings/backup-destinations/retry", {});
		assert.equal(retried.json.copied, 1, JSON.stringify(retried.json));
		assert.deepEqual(await check(), []);
		assert.equal((await events("backup.destination_recovered")).length, 1);
		assert.match((await events("backup.destination_recovered"))[0].message, /Shelf has caught up/);
		await check();
		assert.equal((await events("backup.destination_recovered")).length, 1, "and not again");
	});

	it("is a setting, 24 hours unless changed", async () => {
		assert.equal((await api.get("/api/settings")).json.config.notifications.destinationStaleHours, 24);
		assert.equal(dest.enabled, true);
	});
});

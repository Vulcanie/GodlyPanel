import { describe, it, beforeEach, afterEach } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

// paths.js reads this once when it loads.
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "user-shared-"));
process.env.GHP_DATA_DIR = dir;
const userStore = await import("../../src/server/data/userStore.js");
const roleStore = await import("../../src/server/data/roleStore.js");

const USERS_FILE = path.join(dir, "users.json");
const account = (id, username, role = "admin") => ({
	id,
	username,
	role,
	passwordHash: "x",
	sessionVersion: 1,
	servers: null,
	serverRoles: null,
	disabled: false,
	createdAt: "2026-01-01T00:00:00.000Z",
});

// What the daemon does: rewrite the file behind this process's back (a different size, so a same-tick mtime still shows).
function daemonWrites(users) {
	fs.writeFileSync(USERS_FILE, JSON.stringify({ schemaVersion: 1, users }, null, "\t"));
}

describe("users.json shared with godlyd (GP_TRUSTED_PROXY=1)", () => {
	beforeEach(async () => {
		for (const f of [USERS_FILE, `${USERS_FILE}.bak`]) fs.rmSync(f, { force: true });
		fs.writeFileSync(USERS_FILE, JSON.stringify({ schemaVersion: 1, users: [account("u1", "ann")] }));
		await roleStore.initRoleStore();
		await userStore.initUserStore();
	});
	afterEach(() => {
		delete process.env.GP_TRUSTED_PROXY;
	});

	it("picks up an account the daemon added", () => {
		process.env.GP_TRUSTED_PROXY = "1";
		assert.equal(userStore.getByUsername("bob"), null);
		daemonWrites([account("u1", "ann"), account("u2", "bob", "moderator")]);
		assert.equal(userStore.getByUsername("bob")?.id, "u2");
		assert.equal(userStore.count(), 2);
	});

	it("starts a change from the file, so the daemon's edit is not overwritten", async () => {
		process.env.GP_TRUSTED_PROXY = "1";
		daemonWrites([account("u1", "ann"), account("u2", "bob", "moderator")]);
		await userStore.setPreferences("u1", { checklistDismissed: true });
		const saved = JSON.parse(fs.readFileSync(USERS_FILE, "utf8"));
		assert.deepEqual(saved.users.map((u) => u.username), ["ann", "bob"]);
		assert.deepEqual(saved.users[0].prefs, { checklistDismissed: true });
		// Its own write isn't mistaken for the daemon's.
		assert.equal(userStore.count(), 2);
	});

	it("does not re-read the file when the setting is off", () => {
		daemonWrites([account("u1", "ann"), account("u2", "bob")]);
		assert.equal(userStore.count(), 1);
	});
});

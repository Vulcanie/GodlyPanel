// Runs the Linux platform for real. Skipped everywhere except Linux (CI: .github/workflows/linux.yml).
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { linux } from "../../src/server/platform/linux.js";

const skip = process.platform !== "linux" && "needs Linux";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

test("spawnServer starts a detached process that is found, sampled and terminated", { skip }, async () => {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "gp-plat-"));
	const log = fs.openSync(path.join(dir, "out.log"), "a");
	try {
		const { child } = linux.spawnServer({ launch: { exe: "/bin/sh", argv: ["-c", "echo up; exec sleep 60"] }, fd: log, cwd: dir, env: process.env });
		const pid = child.pid;
		assert.ok(pid > 0);
		await sleep(300);
		assert.ok(fs.readFileSync(path.join(dir, "out.log"), "utf8").includes("up"));
		const found = await linux.listProcesses();
		assert.ok(found.some((p) => (p.pid ?? p.ProcessId) === pid));
		await linux.killTree(pid);
		await sleep(300);
		assert.throws(() => process.kill(pid, 0));
	} finally {
		fs.closeSync(log);
		fs.rmSync(dir, { recursive: true, force: true });
	}
});

import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { startInstance, freePort, until } from "../helpers/instance.js";
import { generateSigningKey, signManifest } from "../helpers/support/updateSignature.js";

// "Update now" on a Linux system install. The panel can't write its own program folder: it leaves the signed release in
// updates/linux for a root-owned updater. This checks the panel's side of that; the updater itself is tested in gp-update.

const sha = (buf) => crypto.createHash("sha256").update(buf).digest("hex");
const NEW = "0.1.0-alpha.99";
const PACKAGE = Buffer.from("the linux package");
const NAME = `godlypanel-${NEW}-linux-x64.tar.gz`;
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

describe("updating a Linux system install", { skip: process.platform !== "linux" }, () => {
	const maker = generateSigningKey();
	let state;
	let github;
	let panel;

	before(async () => {
		state = fs.mkdtempSync(path.join(os.tmpdir(), "gp-updater-"));
		// The marker the installer writes: the folder the updater looks after, here the one the daemon under test runs from.
		fs.writeFileSync(path.join(state, "ready"), `${root}\n`);
		const port = await freePort();
		const base = `http://127.0.0.1:${port}`;
		const manifest = JSON.stringify({ format: 1, version: NEW, electron: "", linux: { name: NAME, size: PACKAGE.length, sha256: sha(PACKAGE) } });
		const assets = { [NAME]: PACKAGE, "update-manifest.json": Buffer.from(manifest), "update-manifest.json.sig": Buffer.from(signManifest(manifest, maker.privatePem)) };
		github = http.createServer((req, res) => {
			if (req.url.startsWith("/repos/")) {
				res.setHeader("Content-Type", "application/json");
				return res.end(JSON.stringify([{ tag_name: `v${NEW}`, name: NEW, body: "", prerelease: true, assets: Object.entries(assets).map(([name, data]) => ({ name, size: data.length, browser_download_url: `${base}/dl/${name}` })) }]));
			}
			const data = assets[decodeURIComponent(req.url.slice("/dl/".length))];
			res.statusCode = data ? 200 : 404;
			res.end(data ?? "");
		});
		await new Promise((resolve) => github.listen(port, "127.0.0.1", resolve));
		panel = await startInstance({
			config: { updates: { check: false, includePrereleases: true, repo: "test/repo" } },
			env: { GHP_UPDATE_API: base, GHP_UPDATE_PUBLIC_KEY: maker.publicKey, GHP_APP_VERSION: "0.1.0-alpha.12", GHP_UPDATE_STATE_DIR: state },
		});
	});
	after(async () => {
		await panel?.stop();
		await new Promise((resolve) => github.close(resolve));
		fs.rmSync(state, { recursive: true, force: true });
	});

	it("offers the Linux package, hands it to the system updater and reports its refusal", async () => {
		const s = (await panel.api.post("/api/updates/panel/check", {})).json;
		assert.deepEqual(s.selfUpdate.support, { ok: true });
		assert.equal(s.selfUpdate.plan.kind, "linux");

		assert.equal((await panel.api.post("/api/updates/panel/install", {})).status, 202);
		const inbox = path.join(panel.dir, "updates", "linux");
		await until(() => fs.existsSync(path.join(inbox, "request")), { timeoutMs: 30_000 });
		assert.deepEqual(fs.readFileSync(path.join(inbox, NAME)), PACKAGE);
		assert.ok(fs.existsSync(path.join(inbox, "update-manifest.json.sig")));

		// What the updater does with a release it will not install.
		fs.rmSync(path.join(inbox, "request"));
		fs.writeFileSync(path.join(state, "update-result.json"), JSON.stringify({ ok: false, version: "", from: "", message: "Not this one.", rolledBack: false, at: new Date().toISOString() }));
		const failed = await until(async () => {
			const u = (await panel.api.get("/api/updates/panel")).json.selfUpdate;
			return u.install.phase === "failed" && u;
		}, { timeoutMs: 30_000 });
		assert.equal(failed.lastUpdate.message, "Not this one.");
	});
});

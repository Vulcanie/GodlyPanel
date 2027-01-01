import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";
import AdmZip from "adm-zip";
import { startInstance } from "../helpers/instance.js";

// A new modded Minecraft server is built from the uploaded CurseForge export: the start scripts, variables.txt from the
// zip's manifest, the mods (from a stand-in CurseForge here) and the zip's own overrides.

const resources = fileURLToPath(new URL("../../resources", import.meta.url));

const pack = () => {
	const zip = new AdmZip();
	zip.addFile("manifest.json", Buffer.from(JSON.stringify({
		name: "Pack",
		minecraft: { version: "1.21.1", modLoaders: [{ id: "neoforge-21.1.5", primary: true }] },
		files: [{ projectID: 1, fileID: 11 }, { projectID: 2, fileID: 22 }, { projectID: 3, fileID: 33 }],
		overrides: "overrides",
	})));
	zip.addFile("overrides/config/a.toml", Buffer.from("a=1"));
	return zip.toBuffer();
};

describe("creating a modded Minecraft server", () => {
	let panel;
	let curseforge;
	let uploadId;

	before(async () => {
		curseforge = http.createServer((req, res) => {
			const base = `http://127.0.0.1:${curseforge.address().port}`;
			const json = (data) => res.setHeader("content-type", "application/json").end(JSON.stringify({ data }));
			if (req.url === "/v1/mods/1/files/11") return json({ id: 11, fileName: "good.jar", downloadUrl: `${base}/jar`, gameVersions: ["1.21.1", "Server", "Client"] });
			if (req.url === "/v1/mods/2/files/22") return json({ id: 22, fileName: "screen.jar", downloadUrl: `${base}/jar`, gameVersions: ["Client"] });
			if (req.url === "/v1/mods/3/files/33") return json({ id: 33, fileName: "blocked.jar", downloadUrl: null, gameVersions: [] });
			if (req.url === "/jar") return res.end("jar bytes");
			res.statusCode = 404;
			res.end();
		});
		await new Promise((resolve) => curseforge.listen(0, "127.0.0.1", resolve));
		panel = await startInstance({
			env: { GHP_CURSEFORGE_API: `http://127.0.0.1:${curseforge.address().port}/v1`, GHP_MODSOURCE_ALLOW_LOOPBACK: "1", GHP_RESOURCE_ROOT: resources },
			prepare: (dir) => fs.writeFileSync(path.join(dir, "secrets.json"), JSON.stringify({ curseForgeApiKey: "test-key" })),
		});
		const up = await panel.api.upload("/api/uploads/modpack", "modpackZip", "pack.zip", pack());
		assert.equal(up.status, 200, JSON.stringify(up.json));
		uploadId = up.json.uploadId;
	});
	after(async () => {
		await panel.stop();
		curseforge.close();
	});

	it("refuses to make one without an uploaded modpack", async () => {
		const r = await panel.api.post("/api/servers", { templateId: "minecraft-modpack", name: "Empty", eulaAccepted: true, port: 25600, rconPort: 25610 });
		assert.equal(r.status, 400, JSON.stringify(r.json));
		assert.match(r.json.error, /No modpack was uploaded/);
	});

	it("puts everything the server needs in its folder", async () => {
		const r = await panel.api.post("/api/servers", { templateId: "minecraft-modpack", name: "Modded", eulaAccepted: true, uploadId, port: 25600, rconPort: 25610, rconPassword: "abcdef", maxMemoryGB: "8" });
		assert.equal(r.status, 200, JSON.stringify(r.json));
		let job;
		for (let i = 0; i < 200; i += 1) {
			job = (await panel.api.get(`/api/servers/create/${r.json.jobId}`)).json;
			if (job.status === "done" || job.status === "error") break;
			await new Promise((resolve) => setTimeout(resolve, 100));
		}
		assert.equal(job.status, "done", JSON.stringify(job));

		const entry = JSON.parse(fs.readFileSync(path.join(panel.dir, "servers.json"), "utf8")).servers.find((s) => s.name === "Modded");
		const file = (...parts) => path.join(entry.installDir, ...parts);
		assert.ok(fs.existsSync(entry.launch.exe), `the program to start is there: ${entry.launch.exe}`);
		for (const name of ["start.bat", "start.ps1", "install_java.ps1"]) {
			assert.equal(fs.readFileSync(file(name), "utf8"), fs.readFileSync(path.join(resources, "templates", "neoforge", name), "utf8"), name);
		}
		const variables = fs.readFileSync(file("variables.txt"), "utf8");
		assert.match(variables, /^MINECRAFT_VERSION=1\.21\.1\r$/m);
		assert.match(variables, /^MODLOADER=NeoForge\r$/m);
		assert.match(variables, /^MODLOADER_VERSION=21\.1\.5\r$/m);
		assert.match(variables, /^JAVA_ARGS="-Xmx8G -Xms4G"\r$/m);
		assert.deepEqual(fs.readdirSync(file("mods")), ["good.jar"], "the client-only mod and the blocked one are left out");
		assert.equal(fs.readFileSync(file("config", "a.toml"), "utf8"), "a=1");
		assert.equal(job.warnings.length, 1, JSON.stringify(job.warnings));
		assert.match(job.warnings[0], /\b3\b/);
		assert.equal(fs.existsSync(path.join(panel.dir, "uploads", uploadId)), false, "the upload is cleared away");
	});
});

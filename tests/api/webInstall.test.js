import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { ROOT, startInstance, tempDir, removeDir } from "../helpers/instance.js";

// A game installed from its maker's website (a template's `webInstall`) is never downloaded without the person agreeing to it: the
// API answers 409 with its own code, and the details the form needs to say what, from where, how big and whether a checksum exists,
// until the request carries acceptWebDownload. The games are packs (TOML) in a folder of their own for this file, so the test games
// sit beside the real ones and nothing under games/ changes.


// The web game: one file, from the maker's site, with the size and SHA-1 the maker publishes.
const WEBGAME = `schema = 1

[game]
id = "webgame"
name = "Web Game"
type = "webgame"
method = "process"
process_name = "java.exe"
description = "Test stand-in for a game installed from its maker's website."

[install]
shared = false

[install.web]
resolver = "mojangServerJar"
version = "1.20.1"
label = "Web Game server 1.0"
kind = "file"
file_name = "server.jar"

[launch]
cwd = ""
exe = "server.jar"
args = ["nogui", "--port", "{port}"]

[entry]
start_script = "Start_Web.bat"
config_path = "server/{slug}/cfg/server.cfg"

[[port]]
key = "port"
label = "Game Port"
default = 9112
proto = "tcp"
`;

// The same game with one extra file it needs (an MSI, pinned by size and SHA-256, signed by its maker).
const WEBGAME_EXTRAS = WEBGAME.replace('id = "webgame"', 'id = "webgame-extras"')
	.replace('name = "Web Game"', 'name = "Web Game With Extras"')
	.replace('type = "webgame"', 'type = "webgame-extras"') +
	`
[[install.web.extra]]
label = "Helper Framework 4.0"
why = "the server will not start without it"
hosts = ["files.example.com"]
url = "https://files.example.com/helper.msi"
kind = "msi"
bytes = 7054848
sha256 = "${"a".repeat(64)}"
signer = "Example Corporation"
pick = '\\.dll$'
expect = ["helper.dll"]
into = ""
`;

describe("creating a server from the maker's website", () => {
	let panel;
	let api;
	let games;

	const create = (body) => api.post("/api/servers", { templateId: "webgame", name: "Web One", ...body });

	before(async () => {
		// A copy of the real games folder, with the two test games beside them: the daemon reads its packs from GP_GAMES_DIR.
		games = tempDir("web-games");
		fs.cpSync(path.join(ROOT, "games"), games, { recursive: true });
		fs.writeFileSync(path.join(games, "webgame.toml"), WEBGAME);
		fs.writeFileSync(path.join(games, "webgame-extras.toml"), WEBGAME_EXTRAS);

		panel = await startInstance({
			prepare: (dir) => fs.mkdirSync(path.join(dir, "servers"), { recursive: true }),
			env: { GP_GAMES_DIR: games },
		});
		api = panel.api;
		await api.put("/api/settings", { paths: { serversRoot: path.join(panel.dir, "servers") } });
	});
	after(async () => {
		await panel.stop();
		removeDir(games);
	});

	it("answers 409 with its own code, and what will be fetched, until the person agrees", async () => {
		const r = await create({ port: 9112 });
		assert.equal(r.status, 409, JSON.stringify(r.json));
		assert.equal(r.json.code, "web-download-not-accepted");
		// The maker's address comes from the daemon's own resolver (no stand-in can be put in its place), so only the shape is checked.
		assert.equal(r.json.details.label, "Web Game server 1.0");
		assert.equal(typeof r.json.details.host, "string");
		assert.equal(typeof r.json.details.size, "number");
		assert.equal(fs.existsSync(path.join(panel.dir, "servers", "web-one")), false, "and no folder was made");
	});

	it("also asks about the extra files a game needs: what, from where, how big, signed by whom", async () => {
		const r = await api.post("/api/servers", { templateId: "webgame-extras", name: "Web Two", port: 9112 });
		assert.equal(r.status, 409, JSON.stringify(r.json));
		assert.equal(r.json.code, "web-download-not-accepted");
		assert.deepEqual(r.json.details.extras, [
			{ label: "Helper Framework 4.0", why: "the server will not start without it", host: "files.example.com", size: 7054848, sizeText: "6.7 MB", signer: "Example Corporation" },
		]);
		assert.match(r.json.error, /Helper Framework 4\.0/);
		assert.equal("extras" in (await api.post("/api/servers", { templateId: "webgame", name: "Web One", port: 9112 })).json.details, false, "a game with none says nothing of them");
	});

	it("takes anything but a real true for no", async () => {
		for (const acceptWebDownload of ["true", 1, "yes", false, null]) {
			const r = await create({ port: 9112, acceptWebDownload });
			assert.equal(r.status, 409, JSON.stringify(acceptWebDownload));
			assert.equal(r.json.code, "web-download-not-accepted");
		}
	});
});

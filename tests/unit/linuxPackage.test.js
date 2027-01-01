import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";

// The .deb and .rpm have to make the service's user and folders, which only their after-install script does.
test("the Linux packages run the after-install script", () => {
	const shell = new URL("../../rust/shell/", import.meta.url);
	const { linux } = JSON.parse(fs.readFileSync(new URL("tauri.conf.json", shell), "utf8")).bundle;
	for (const kind of ["deb", "rpm"]) {
		assert.ok(linux[kind].postInstallScript, `${kind} names no after-install script`);
		assert.match(fs.readFileSync(new URL(linux[kind].postInstallScript, shell), "utf8"), /useradd .*godlypanel/);
	}
});

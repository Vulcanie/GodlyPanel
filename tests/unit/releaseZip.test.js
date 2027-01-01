import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";

// The 0.x app's updater (alpha.26 and earlier) takes a full package only when it holds both GodlyPanel.exe and
// resources/app.asar. The native app has no archive, so the release zip carries a stand-in: without it nobody's Update
// button could move off 0.x.
test("the Windows release zip holds what a 0.x updater insists on", () => {
	const workflow = fs.readFileSync(new URL("../../.github/workflows/shell.yml", import.meta.url), "utf8");
	const step = workflow.slice(workflow.indexOf("- name: Portable zip"), workflow.indexOf("Compress-Archive"));
	assert.match(step, /GodlyPanel\.exe/);
	assert.match(step, /\$tmp\/resources\/app\.asar/);
});

// The shell looks for bin/godlyd.exe, app/ and the rest beside GodlyPanel.exe, where tauri.conf.json puts them for the
// installer. A zip that nests them under resources/ starts and then cannot find godlyd.
test("the Windows release zip is laid out like the installer", () => {
	const conf = JSON.parse(fs.readFileSync(new URL("../../rust/shell/tauri.conf.json", import.meta.url), "utf8"));
	assert.equal(conf.bundle.resources["../../dist/stage/"], "./");
	const workflow = fs.readFileSync(new URL("../../.github/workflows/shell.yml", import.meta.url), "utf8");
	const step = workflow.slice(workflow.indexOf("- name: Portable zip"), workflow.indexOf("Compress-Archive"));
	assert.match(step, /Copy-Item dist\/stage\/\* \$tmp -Recurse/);
	assert.doesNotMatch(step, /Copy-Item dist\/stage \$tmp\/resources/);
});

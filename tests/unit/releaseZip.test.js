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

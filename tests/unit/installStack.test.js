// The Linux installer gives the panel an icon in the applications menu. It is run here for one user, from a made-up
// package, with a stand-in systemctl, so nothing on this machine is installed or started.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const skip = process.platform === "win32" ? "the Linux installer" : false;

test("the installer adds a menu entry that opens the panel", { skip }, (t) => {
	const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "gp-install-"));
	t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
	const pack = path.join(tmp, "godlypanel");
	const linux = path.join(pack, "packaging", "linux");
	fs.mkdirSync(linux, { recursive: true });
	fs.mkdirSync(path.join(pack, "bin"));
	fs.writeFileSync(path.join(pack, "bin", "godlystack"), "#!/bin/sh\n", { mode: 0o755 });
	for (const f of ["install-stack.sh", "godlypanel-user.service", "godlypanel-web.desktop"]) {
		fs.copyFileSync(path.join(repo, "packaging", "linux", f), path.join(linux, f));
	}
	// build-stack-tarball.mjs puts the window app's icon here.
	fs.copyFileSync(path.join(repo, "rust", "shell", "icons", "icon.png"), path.join(linux, "godlypanel.png"));
	const stubs = path.join(tmp, "stubs");
	fs.mkdirSync(stubs);
	fs.writeFileSync(path.join(stubs, "systemctl"), "#!/bin/sh\n", { mode: 0o755 });

	const data = path.join(tmp, "share");
	execFileSync("sh", [path.join(linux, "install-stack.sh"), "--user"], {
		env: { PATH: `${stubs}:${process.env.PATH}`, HOME: tmp, USER: "someone", XDG_DATA_HOME: data, XDG_CONFIG_HOME: path.join(tmp, "config") },
		stdio: "pipe",
	});

	const entry = fs.readFileSync(path.join(data, "applications", "godlypanel-web.desktop"), "utf8");
	assert.match(entry, /^Exec=xdg-open http:\/\/127\.0\.0\.1:8765\/$/m);
	assert.match(entry, /^Icon=godlypanel-web$/m);
	assert.ok(fs.existsSync(path.join(data, "icons", "hicolor", "256x256", "apps", "godlypanel-web.png")));
});

// Builds the payload every non-Electron package is made from (ADR-016): one folder with the Node app, the UI build, the games data,
// a Node runtime, the Rust programs and the bundled scripts and templates.
//
//   node scripts/stage-app.mjs [--out dist/stage] [--node <path to node>] [--bin-dir rust/target/release] [--skip-install]
//
// Layout of the output (the Tauri bundle and the Linux tarball both copy it as it is, into the app's resource folder):
//   app/        package.json, src/, games/ (toml + runtime/), ui/build/, node_modules/ (production only)
//   node/       node(.exe)                      the Node runtime (GHP_NODE); removed in S9
//   bin/        godlyd, godlystack, gp-apply-update (.exe on Windows)
//   scripts/ templates/                         the repo's resources/ folder (the shell's GHP_RESOURCE_ROOT is the output folder)
//   stage-manifest.json                         what was staged and with what versions
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const arg = (name, fallback) => {
	const i = args.indexOf(`--${name}`);
	return i >= 0 && args[i + 1] ? args[i + 1] : fallback;
};
const exe = process.platform === "win32" ? ".exe" : "";
const out = path.resolve(root, arg("out", "dist/stage"));
const nodeBin = path.resolve(arg("node", process.execPath));
const binDir = path.resolve(root, arg("bin-dir", "rust/target/release"));
const skipInstall = args.includes("--skip-install");

const copy = (from, to, filter) => fs.cpSync(from, to, { recursive: true, filter });
const mustExist = (p, hint) => {
	if (!fs.existsSync(p)) throw new Error(`${p} is missing. ${hint}`);
};

mustExist(path.join(root, "ui", "build", "index.html"), "Run `npm run build:ui` first.");
mustExist(nodeBin, "Pass --node <path>.");
const programs = ["godlyd", "godlystack", "gp-apply-update"];
for (const p of programs) mustExist(path.join(binDir, p + exe), "Run `cargo build --release -p godlyd -p gp-shell-core -p gp-update` in rust/ first (or pass --bin-dir).");

fs.rmSync(out, { recursive: true, force: true });
fs.mkdirSync(path.join(out, "app"), { recursive: true });

// The Node app.
const pkg = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8"));
const appPkg = { name: pkg.name, version: pkg.version, type: pkg.type, dependencies: pkg.dependencies, license: pkg.license };
fs.writeFileSync(path.join(out, "app", "package.json"), JSON.stringify(appPkg, null, "\t"));
copy(path.join(root, "src"), path.join(out, "app", "src"));
copy(path.join(root, "games"), path.join(out, "app", "games"));
copy(path.join(root, "ui", "build"), path.join(out, "app", "ui", "build"));

// Production dependencies only, installed from the lock file so the result is the tested set.
if (!skipInstall) {
	const work = fs.mkdtempSync(path.join(os.tmpdir(), "gp-stage-"));
	try {
		fs.copyFileSync(path.join(root, "package-lock.json"), path.join(work, "package-lock.json"));
		fs.copyFileSync(path.join(out, "app", "package.json"), path.join(work, "package.json"));
		execFileSync(process.platform === "win32" ? "npm.cmd" : "npm", ["ci", "--omit=dev", "--ignore-scripts"], { cwd: work, stdio: "inherit", shell: process.platform === "win32" });
		copy(path.join(work, "node_modules"), path.join(out, "app", "node_modules"), (src) => !/[\\/]node_modules[\\/][^\\/]+[\\/](test|__tests__|tests|example|examples|doc|docs)([\\/]|$)/.test(src) && !src.endsWith(".map"));
	} finally {
		fs.rmSync(work, { recursive: true, force: true });
	}
}

// The runtime and the Rust programs.
fs.mkdirSync(path.join(out, "node"), { recursive: true });
fs.copyFileSync(nodeBin, path.join(out, "node", `node${exe}`));
fs.mkdirSync(path.join(out, "bin"), { recursive: true });
for (const p of programs) fs.copyFileSync(path.join(binDir, p + exe), path.join(out, "bin", p + exe));

// Scripts and templates (the Windows scripts are shipped on every OS: the Node code picks by platform).
// (Child by child: copying the folder onto the existing output folder crashes Node 22 on Windows.)
for (const entry of fs.readdirSync(path.join(root, "resources"))) copy(path.join(root, "resources", entry), path.join(out, entry));

const manifest = {
	version: pkg.version,
	platform: process.platform,
	arch: process.arch,
	node: process.version,
	staged: new Date().toISOString(),
	files: fs.readdirSync(out).sort(),
};
fs.writeFileSync(path.join(out, "stage-manifest.json"), JSON.stringify(manifest, null, 2));
console.log(`Staged ${pkg.version} for ${process.platform}/${process.arch} in ${out}`);

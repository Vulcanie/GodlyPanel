// Builds the payload every package is made from (ADR-016): one folder with the Rust programs, the UI build, the games data and the
// bundled scripts and templates. Nothing in it needs Node.js.
//
//   node scripts/stage-app.mjs [--out dist/stage] [--bin-dir rust/target/release]
//
// Layout of the output (the Tauri bundle and the Linux tarball both copy it as it is, into the app's resource folder):
//   app/        games/ (toml + runtime/), ui/build/
//   bin/        godlyd, godlystack, gp-apply-update (.exe on Windows)
//   scripts/ templates/                         the repo's resources/ folder (the shell's GHP_RESOURCE_ROOT is the output folder)
//   stage-manifest.json                         what was staged and with what versions
import fs from "node:fs";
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
const binDir = path.resolve(root, arg("bin-dir", "rust/target/release"));

const copy = (from, to, filter) => fs.cpSync(from, to, { recursive: true, filter });
const mustExist = (p, hint) => {
	if (!fs.existsSync(p)) throw new Error(`${p} is missing. ${hint}`);
};

mustExist(path.join(root, "ui", "build", "index.html"), "Run `npm run build:ui` first.");
const programs = ["godlyd", "godlystack", "gp-apply-update"];
for (const p of programs) mustExist(path.join(binDir, p + exe), "Run `cargo build --release -p godlyd -p gp-shell-core -p gp-update` in rust/ first (or pass --bin-dir).");

fs.rmSync(out, { recursive: true, force: true });
fs.mkdirSync(path.join(out, "app"), { recursive: true });

const pkg = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8"));
copy(path.join(root, "games"), path.join(out, "app", "games"));
copy(path.join(root, "ui", "build"), path.join(out, "app", "ui", "build"));

fs.mkdirSync(path.join(out, "bin"), { recursive: true });
for (const p of programs) fs.copyFileSync(path.join(binDir, p + exe), path.join(out, "bin", p + exe));

// Scripts and templates (the Windows scripts are shipped on every OS: the program picks by platform).
// (Child by child: copying the folder onto the existing output folder crashes Node 22 on Windows.)
for (const entry of fs.readdirSync(path.join(root, "resources"))) copy(path.join(root, "resources", entry), path.join(out, entry));

const manifest = {
	version: pkg.version,
	platform: process.platform,
	arch: process.arch,
	staged: new Date().toISOString(),
	files: fs.readdirSync(out).sort(),
};
fs.writeFileSync(path.join(out, "stage-manifest.json"), JSON.stringify(manifest, null, 2));
console.log(`Staged ${pkg.version} for ${process.platform}/${process.arch} in ${out}`);

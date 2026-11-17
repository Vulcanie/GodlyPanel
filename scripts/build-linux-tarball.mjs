// Builds dist/godlypanel-<version>-linux.tar.gz: server source, production node_modules, built UI, games packs, systemd unit.
// Run on a Linux (or any) machine with tar available: `npm run build:ui && node scripts/build-linux-tarball.mjs`.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const pkg = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8"));
if (!fs.existsSync(path.join(root, "ui", "build", "index.html"))) throw new Error("ui/build is missing: run `npm run build:ui` first");

const stage = fs.mkdtempSync(path.join(os.tmpdir(), "godlypanel-"));
const top = path.join(stage, "godlypanel");
fs.mkdirSync(path.join(top, "ui"), { recursive: true });
for (const p of ["src", "games", "packaging", "package.json", "package-lock.json", "LICENSE", "THIRD_PARTY_NOTICES.md", "docs/linux-install.md"]) {
	const from = path.join(root, p);
	if (!fs.existsSync(from)) continue;
	fs.cpSync(from, path.join(top, p), { recursive: true });
}
fs.cpSync(path.join(root, "ui", "build"), path.join(top, "ui", "build"), { recursive: true });
execFileSync("npm", ["ci", "--omit=dev", "--ignore-scripts"], { cwd: top, stdio: "inherit", shell: process.platform === "win32" });

fs.mkdirSync(path.join(root, "dist"), { recursive: true });
const out = path.join(root, "dist", `godlypanel-${pkg.version}-linux.tar.gz`);
execFileSync("tar", ["-czf", out, "-C", stage, "godlypanel"], { stdio: "inherit" });
fs.rmSync(stage, { recursive: true, force: true });
console.log(out);

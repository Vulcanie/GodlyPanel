// The headless Linux package (ADR-016): the staged payload (scripts/stage-app.mjs) plus the systemd units and installers, as
//   dist/godlypanel-<version>-linux-<arch>.tar.gz   (top folder godlypanel/)
// Run on Linux, after stage-app.mjs has staged a Linux payload (the Linux Rust programs): modes and the executable bits
// come from the staged files, so a payload staged on Windows is refused.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const stage = path.resolve(root, process.argv[2] ?? "dist/stage");
const manifestPath = path.join(stage, "stage-manifest.json");
if (!fs.existsSync(manifestPath)) throw new Error(`${stage} has no stage-manifest.json. Run scripts/stage-app.mjs first.`);
const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
if (manifest.platform !== "linux") throw new Error(`The staged payload is for ${manifest.platform}; build the tarball from a Linux payload.`);

const work = path.join(root, "dist", "tarball-work");
const top = path.join(work, "godlypanel");
fs.rmSync(work, { recursive: true, force: true });
fs.mkdirSync(top, { recursive: true });
fs.cpSync(stage, top, { recursive: true });
fs.mkdirSync(path.join(top, "packaging", "linux"), { recursive: true });
for (const f of ["godlypanel-stack.service", "godlypanel-user.service", "install-stack.sh", "godlypanel.desktop", "godlypanel-update.path", "godlypanel-update.service", "godlypanel-web.desktop"]) {
	fs.copyFileSync(path.join(root, "packaging", "linux", f), path.join(top, "packaging", "linux", f));
}
fs.copyFileSync(path.join(root, "rust", "shell", "icons", "icon.png"), path.join(top, "packaging", "linux", "godlypanel.png"));
fs.chmodSync(path.join(top, "packaging", "linux", "install-stack.sh"), 0o755);
for (const f of ["godlyd", "godlystack", "gp-apply-update"]) fs.chmodSync(path.join(top, "bin", f), 0o755);

const out = path.join(root, "dist", `godlypanel-${manifest.version}-linux-${manifest.arch}.tar.gz`);
fs.mkdirSync(path.dirname(out), { recursive: true });
execFileSync("tar", ["-czf", out, "-C", work, "godlypanel"], { stdio: "inherit" });
fs.rmSync(work, { recursive: true, force: true });
console.log(out);

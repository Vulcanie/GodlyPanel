// Writes dist/update-manifest.json, the file the app's updater reads first: the one download that belongs to this
// release (the whole package: the Windows portable zip), its size and SHA-256. Run by the release workflow once the zip
// is final (after signing, if any), so the checksum is of exactly what is attached to the release.
//
//   node scripts/release-manifest.mjs [dist-folder]
//
// The format is the updater's format 1 (rust/crates/gp-update/src/manifest.rs). The native app has no separate runtime to
// match, so `electron` is empty; the field stays because 0.x copies that update to 1.0 still read it.
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const dist = path.resolve(process.argv[2] ?? "dist");
const version = JSON.parse(fs.readFileSync(path.resolve("package.json"), "utf8")).version;
const name = `GodlyPanel-${version}-win.zip`;
const file = path.join(dist, name);
if (!fs.existsSync(file)) throw new Error(`No ${name} in ${dist}.`);
const full = { name, size: fs.statSync(file).size, sha256: crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex") };
const manifest = { format: 1, version, electron: "", full };
fs.writeFileSync(path.join(dist, "update-manifest.json"), JSON.stringify(manifest, null, 2));
console.log(JSON.stringify(manifest, null, 2));

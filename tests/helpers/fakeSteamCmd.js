// A stand-in for SteamCMD that runs as a real program (the update flow spawns it). It is the gp-install test binary,
// `fakesteamcmd`: with no scenario beside it, every run prints SteamCMD's closing "Success!" line and exits 0.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const exe = process.platform === "win32" ? "fakesteamcmd.exe" : "fakesteamcmd";
const built = path.join(ROOT, "rust", "target", "debug", exe);

function ensureBuilt() {
	if (fs.existsSync(built)) return;
	execFileSync("cargo", ["build", "-p", "gp-install", "--bin", "fakesteamcmd"], { cwd: path.join(ROOT, "rust"), stdio: "inherit" });
}

/** Copies the fake SteamCMD into `dir` and returns the path to give a server as its steamCmdPath. */
export function fakeSteamCmd(dir) {
	ensureBuilt();
	const dest = path.join(dir, exe);
	fs.copyFileSync(built, dest);
	return dest;
}

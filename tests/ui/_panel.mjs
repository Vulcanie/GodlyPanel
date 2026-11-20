// Starts the panel (godlyd) for a browser test: a throwaway data folder, a fixed port, the built interface from ui/build.
// The daemon is GP_GODLYD, else the debug build in rust/target (run "cargo build -p godlyd" in rust/ first).
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const repo = path.resolve(import.meta.dirname, "..", "..");

export function godlydBinary() {
	if (process.env.GP_GODLYD) return process.env.GP_GODLYD;
	const exe = path.join(repo, "rust", "target", "debug", process.platform === "win32" ? "godlyd.exe" : "godlyd");
	if (!fs.existsSync(exe)) throw new Error(`The browser tests need the daemon: run "cargo build -p godlyd" in rust/, or set GP_GODLYD. Looked for ${exe}`);
	return exe;
}

/** @param {{root: string, port: number, env?: Record<string, string>}} options */
export function spawnPanel({ root, port, env = {} }) {
	return spawn(godlydBinary(), [], {
		env: {
			...process.env,
			GHP_DATA_DIR: root,
			GHP_PORT: String(port),
			GHP_RESOURCE_ROOT: path.join(repo, "resources"),
			GHP_UI_DIR: path.join(repo, "ui", "build"),
			GP_GAMES_DIR: path.join(repo, "games"),
			GP_PROFILES: path.join(repo, "games", "runtime", "profiles.toml"),
			...env,
		},
		stdio: "ignore",
	});
}

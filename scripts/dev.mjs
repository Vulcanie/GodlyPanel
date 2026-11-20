// Runs the panel from source: godlyd (cargo run) serving the interface built into ui/build, with the data in ./data-dev.
//
//   npm run dev     builds the interface first, then starts the daemon
//   npm start       starts the daemon on the interface already built
//
// Needs the Rust toolchain (rust/rust-toolchain.toml pins it). The panel is at http://127.0.0.1:8765 unless GHP_PORT is set.
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const data = process.env.GHP_DATA_DIR ?? path.join(root, "data-dev");
fs.mkdirSync(data, { recursive: true });

const child = spawn("cargo", ["run", "-p", "godlyd"], {
	cwd: path.join(root, "rust"),
	stdio: "inherit",
	env: {
		...process.env,
		GHP_DATA_DIR: data,
		GHP_UI_DIR: path.join(root, "ui", "build"),
		GHP_RESOURCE_ROOT: path.join(root, "resources"),
		GP_GAMES_DIR: path.join(root, "games"),
		GP_PROFILES: path.join(root, "games", "runtime", "profiles.toml"),
	},
});
child.on("exit", (code) => process.exit(code ?? 0));

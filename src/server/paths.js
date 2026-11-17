import path from "node:path";
import fs from "node:fs";
import { platform } from "./platform/index.js";

// Every writable path the server touches hangs off one root, handed down from
// the Electron main process as GHP_DATA_DIR. This replaces the nine
// `path.resolve("some/relative/literal")` calls the original API used, all of
// which silently depended on process.cwd() being the repo root — an assumption
// that does not survive being launched from a packaged app, where cwd is
// arbitrary and the app directory is a read-only asar archive.
const FALLBACK_DATA_DIR = path.resolve(process.cwd(), "data");

export const dataDir = process.env.GHP_DATA_DIR || platform.defaultDataDir() || FALLBACK_DATA_DIR;

// Where secrets.json lives. The app hands down a hidden folder beside the data folder (GHP_SECRETS_DIR), so a copy or backup of
// `data` doesn't carry the signing key, RCON passwords and cloud/Discord secrets with it. Without it (tests, a bare `node`
// run) it stays in the data folder, as it was before.
export const secretsDir = process.env.GHP_SECRETS_DIR ? path.resolve(process.env.GHP_SECRETS_DIR) : dataDir;

export const paths = {
	dataDir,
	secretsDir,
	// Only read now, by the one-time migration in secretsStore — the server
	// list itself moved to servers.json and credentials to secrets.json.
	legacyServersFile: path.join(dataDir, "servers.js"),
	envFile: path.join(dataDir, ".env"),
	logsDir: path.join(dataDir, "logs"),
	// Output of servers the panel launched itself (windowless mode).
	serverLogsDir: path.join(dataDir, "logs", "servers"),
	uploadsDir: path.join(dataDir, "uploads"),
	creationLogsDir: path.join(dataDir, "jobs", "creation"),
	updateLogsDir: path.join(dataDir, "jobs", "update"),
	buildVersionsFile: path.join(dataDir, "state", "build-versions.json"),
	// One list per server of recent game updates: what version it went from and to, and whether it came back. Kept for the Update panel.
	updateHistoryFile: path.join(dataDir, "state", "updates-history.json"),
	autoUpdateFile: path.join(dataDir, "state", "auto-update-settings.json"),
	discordMessageIdFile: path.join(dataDir, "state", "discord-message-id.json"),
	appearanceFile: path.join(dataDir, "appearance.json"),
	// Artwork fetched from Steam is disposable — delete it and it comes back.
	// Artwork the user uploaded is not, so it lives outside cache/.
	artCacheDir: path.join(dataDir, "cache", "art"),
	customArtDir: path.join(dataDir, "art"),
	// Default parent dir for newly created game servers. Becomes a real
	// configurable setting in Stage 2; until then it mirrors the layout the
	// existing servers already use so an imported setup stays coherent.
	serversRoot: process.env.GHP_SERVERS_ROOT || path.join(dataDir, "servers"),
};

/** Create every directory the server writes into, before anything needs them. */
export function ensureDataDirs() {
	for (const dir of [
		paths.dataDir,
		paths.logsDir,
		paths.serverLogsDir,
		paths.uploadsDir,
		paths.creationLogsDir,
		paths.updateLogsDir,
		paths.customArtDir,
		path.join(paths.dataDir, "state"),
	]) {
		fs.mkdirSync(dir, { recursive: true });
	}
}

import { GAME_MODULES } from "../games/modules.js";
// Where each game writes its own log. A `dir` entry is a folder of logs (the newest
// few are offered); a `file` entry is one file. Folders that don't exist are
// skipped. `base` and `rel` work as in backupTemplates.js.
//
// Only Conan Exiles has been checked against a real install; the rest are the
// documented locations. Games that only print to their console have no entry, and
// for any server started with no window the panel also keeps what it printed.

export const LOG_TEMPLATES = {
	conan: [{ kind: "dir", base: "working", rel: "ConanSandbox/Saved/Logs", label: "Game log" }],
	// Valheim prints to its console; the start script sends it to this file (-logFile).
	valheim: [{ kind: "file", base: "working", rel: "valheim_server.log", label: "Server log" }],
	"ark-asa": [{ kind: "dir", base: "working", rel: "ShooterGame/Saved/Logs", label: "Game log" }],
	"ark-ase": [{ kind: "dir", base: "working", rel: "../../Saved/Logs", label: "Game log" }],
	enshrouded: [{ kind: "dir", base: "working", rel: "logs", label: "Server log" }],
	dragonwilds: [{ kind: "dir", base: "working", rel: "RSDragonwilds/Saved/Logs", label: "Game log" }],
	windrose: [{ kind: "dir", base: "working", rel: "R5/Saved/Logs", label: "Game log" }],
	// Launch.log, which the game fills in as it goes and keeps a timestamped copy of on every start (checked on a real
	// install). A server the panel made has the game at its folder's root; one set up with SteamCMD by hand is
	// usually under steamappscommon.
	subsistence: [
		{ kind: "dir", base: "install", rel: "UDKGame/Logs", label: "Game log" },
		{ kind: "dir", base: "install", rel: "steamapps/common/Subsistence Dedicated Server/UDKGame/Logs", label: "Game log" },
	],
	rust: [{ kind: "file", base: "working", rel: "rustserver.log", label: "Server log" }],
	satisfactory: [{ kind: "dir", base: "working", rel: "FactoryGame/Saved/Logs", label: "Game log" }],
	corekeeper: [{ kind: "file", base: "working", rel: "CoreKeeperServerLog.txt", label: "Server log" }],
	sotf: [{ kind: "dir", base: "working", rel: "userdata/logs", label: "Server log" }],
	vrising: [{ kind: "file", base: "working", rel: "logs/VRisingServer.log", label: "Server log" }],
	zomboid: [{ kind: "dir", base: "working", rel: "zomboid/Logs", label: "Game log" }],
	"7days": [{ kind: "file", base: "working", rel: "output_log.txt", label: "Server log" }],
	// Palworld's server writes no log file at all (its Shipping build logs to the console only:
	// checked on a real install), so there is nothing to list; a server started with no window
	// keeps what it printed.
	"minecraft-modpack": [
		{ kind: "file", base: "working", rel: "logs/latest.log", label: "Server log" },
		{ kind: "dir", base: "working", rel: "crash-reports", label: "Crash reports" },
	],
};

// Games added one module each (see games/index.js).
for (const m of GAME_MODULES) if (m.logs) LOG_TEMPLATES[m.template.type] = m.logs;


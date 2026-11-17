import { resolveResource } from "../../shared/resources.js";
import { platform as currentPlatform } from "../platform/index.js";

// Pack games are started without a .bat: PowerShell's Start-Process runs the game program itself, with the
// pack's argument line, folder and environment (the environment is passed on the spawn, not through the shell).
// The script only chooses the window style; nothing is run through cmd.

const SCRIPT = resolveResource("scripts/launch-direct.ps1");

/** True for a server whose launch came from a game pack on Windows (the data is the whole recipe). */
export function isDirectLaunch(server, platform = currentPlatform.id) {
	return (platform === "win32" || platform === "windows") && server?.launch?.fromPack === true && typeof server.launch.exe === "string";
}

/** The PowerShell arguments for launch-direct.ps1. `mode` is "minimized" or "hidden". */
export function directLaunchArgs(server, mode) {
	const l = server.launch;
	const args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", SCRIPT, "-FilePath", l.exe, "-WindowStyle", mode === "minimized" ? "Minimized" : "Hidden"];
	if (l.cwd) args.push("-WorkingDir", l.cwd);
	if (l.args) args.push("-ArgLine", l.args);
	return args;
}

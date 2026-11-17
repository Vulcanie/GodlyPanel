import { platform } from "../platform/index.js";
import path from "node:path";
import { findMatches } from "./serverResourceStats.js";

// Some servers can't have their launch read out of a start script — Minecraft's
// goes through a PowerShell installer chain, 7 Days to Die's is full of loops
// and WMIC calls. But when one is running, Windows knows exactly how it was
// started, and that is what "no window" mode needs. So: find the server's
// process (by the same matching the CPU/RAM stats use) and read its command
// line.

/** Every running process in the shape the stats matcher expects (the Windows CIM names). */
async function listProcesses() {
	const list = await platform.listProcesses();
	if (!list) throw new Error("Couldn't read the list of running programs.");
	return list.map((p) => ({ ProcessId: p.pid, Name: p.name, ExecutablePath: p.path, CommandLine: p.commandLine }));
}

const ownersOfPorts = (ports) => platform.portOwners(ports);

/** Everything after the program name on a Windows command line. */
export function argumentsOf(commandLine, exe) {
	const line = String(commandLine ?? "").trim();
	if (line.startsWith('"')) {
		const close = line.indexOf('"', 1);
		return close === -1 ? "" : line.slice(close + 1).trim();
	}
	// Unquoted: the full path (which may contain spaces) or, failing that, a bare name.
	if (exe && line.toLowerCase().startsWith(exe.toLowerCase())) return line.slice(exe.length).trim();
	const space = line.search(/\s/);
	return space === -1 ? "" : line.slice(space).trim();
}

/**
 * @returns {Promise<{ ok: true, launch: object, notes: string[] } | { ok: false, reason: string }>}
 */
export async function captureLaunch(server) {
	let processes;
	try {
		processes = await listProcesses();
	} catch (err) {
		return { ok: false, reason: err.message };
	}

	// The stats matcher compares names without ".exe" (that's how the
	// performance counters report them; this list comes from a different class).
	const adapted = processes
		.filter((p) => p.Name)
		.map((p) => ({ ...p, Name: p.Name.replace(/\.exe$/i, ""), ProcessId: p.ProcessId }));
	let matches = findMatches(server, adapted).filter((p) => p.ExecutablePath && p.CommandLine);
	// Not recognised by name or command line (a Minecraft server the panel made, for one): the program that
	// is listening on this server's own ports is it.
	if (matches.length === 0) {
		const owners = new Set(await ownersOfPorts([server.rconPort, server.port, server.queryPort]));
		matches = adapted.filter((p) => owners.has(Number(p.ProcessId)) && p.ExecutablePath && p.CommandLine);
	}

	if (matches.length === 0) {
		return {
			ok: false,
			reason:
				"That server isn't running (or couldn't be recognised), so there's nothing to copy. Start it the way you normally do, then try again.",
		};
	}

	const process_ = matches[0];
	const exe = process_.ExecutablePath;
	const args = argumentsOf(process_.CommandLine, exe);
	const notes = [];

	if (matches.length > 1) {
		notes.push(`${matches.length} processes matched; the first was used.`);
	}
	// ServerPackCreator's start.ps1 rewrites this file from variables.txt on every
	// start. Launching directly reads whatever is in it now.
	if (/@user_jvm_args\.txt/i.test(args)) {
		notes.push(
			"This uses user_jvm_args.txt as it is now. Your start script rewrites that file from variables.txt each time it runs, so in No window mode a change to the memory settings in variables.txt won't apply until you edit user_jvm_args.txt too.",
		);
	}
	notes.push("Environment variables your start script sets aren't visible from outside, so they aren't copied.");

	return {
		ok: true,
		launch: { exe, args, cwd: server.workingDir || path.dirname(exe) },
		notes,
	};
}

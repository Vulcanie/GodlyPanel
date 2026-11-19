import { serverStatus, pollServerNow } from "./pollingService.js";
import { checkProcess } from "./processCheck.js";
import { findServerProcesses, ownedProgramRunning, ownedProgramGone, listByNameShared } from "./serverProcesses.js";
import { getRecordedPid } from "./windowlessLauncher.js";
import { client as engine, rustOwned } from "./processClient.js";

// Every Minecraft server is "java.exe", so the image name says nothing about
// which server is running.
const SHARED_PROGRAM = /^javaw?(\.exe)?$/i;

/**
 * Is the server's program running? true/false when its image name says so; null
 * when it can't be told from the name (Minecraft's java.exe, or no process name).
 */
export async function isProgramAlive(server, { shared = false } = {}) {
	if (!server.processName || SHARED_PROGRAM.test(server.processName)) return null;
	// Its own program, not another server's that happens to share the name. `shared`: from the listing every server in this
	// moment is answered from, not a lookup of its own (for what asks about many servers on a timer).
	const found = await findServerProcesses(server, shared ? { list: listByNameShared } : undefined);
	return found.unknown ? null : found.owned.length > 0; // null: the lookup failed, so it can't be told
}

/**
 * Is this server running right now? Used before anything that mustn't happen to
 * a live server: changing its ports (a running game keeps the old ones until it
 * restarts) and deleting it.
 *
 * The polled status can be a few seconds old, so where the process can be
 * looked at directly it is; and a server the panel launched itself is also
 * caught by its recorded process id.
 */
export async function isServerRunning(server) {
	// The daemon owns the processes and its answer is current; the polled status here can be a couple of seconds behind.
	if (rustOwned()) return Boolean((await engine.state(server.name, Boolean(serverStatus[server.name]?.online))).running);
	let running = Boolean(serverStatus[server.name]?.online);
	if (running && server.method === "process") {
		// If looking at where it runs from fails, it counts as running: see ownedProgramRunning.
		running = (await checkProcess(server.processName, { fresh: true })) && ownedProgramRunning(await findServerProcesses(server));
	}
	if (!running) running = Boolean(await getRecordedPid(server));
	return running;
}

/**
 * Has this server really finished stopping? Stricter than "not running": for
 * waiting on a stop before copying its files or starting it again, where
 * a game still writing its save is as bad as one that is still up. Looks at the
 * process itself where its name identifies the server, and otherwise at a fresh
 * poll rather than the last cycle's.
 */
export async function isFullyStopped(server) {
	if (rustOwned()) return Boolean((await engine.state(server.name)).fullyStopped);
	if (await getRecordedPid(server)) return false;
	if (server.processName && !SHARED_PROGRAM.test(server.processName)) {
		return ownedProgramGone(await findServerProcesses(server)); // a failed lookup is not "gone"
	}
	const status = await pollServerNow(server.name);
	return !status?.online;
}

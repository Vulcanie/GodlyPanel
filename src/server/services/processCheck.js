import { platform } from "../platform/index.js";

// One `tasklist` for everyone. This used to spawn a filtered tasklist per
// process-detected server per poll — six or seven spawns at ~140ms each, every
// cycle. A single unfiltered listing is ~300ms and answers all of them, and
// the snapshot is shared for a moment so servers checked in the same cycle
// (or a stop routine polling for exit) don't each pay for their own.
const SNAPSHOT_TTL_MS = 1500;
let cached = null;

function takeSnapshot() {
	return platform.processNameSnapshot();
}

function snapshot(fresh = false) {
	const now = Date.now();
	if (fresh || !cached || now - cached.at > SNAPSHOT_TTL_MS) {
		cached = { at: now, names: takeSnapshot() };
	}
	return cached.names;
}

/**
 * Is `listed` (an image name as `tasklist` printed it) the program called `wanted`? Case does not matter, and a name cut to
 * 25 characters counts, in case a Windows build cuts them. Shared with everything else that reads tasklist's output, so none of
 * them compares the full name with a cut one (which never matches for a long name).
 */
export function sameImage(listed, wanted) {
	const a = String(listed ?? "").trim().toLowerCase();
	const b = String(wanted ?? "").trim().toLowerCase();
	return a !== "" && (a === b || (b.length > 25 && a === b.slice(0, 25)));
}

/**
 * True if a process with this image name is running. Never throws.
 * `fresh` skips the shared snapshot, for a decision that mustn't act on
 * a reading up to a couple of seconds old.
 */
export async function checkProcess(processName, { fresh = false } = {}) {
	// A server set to process-detection without a processName is simply
	// undetectable, not a reason to bring the panel down.
	if (typeof processName !== "string" || processName.trim() === "") return false;

	const names = await snapshot(fresh);
	if (!names) return false;

	// The CSV listing has the full image name (only its table view cuts names to 25
	// characters). Unreal servers have long ones, e.g. RSDragonwildsServer-Win64-Shipping.exe,
	// which a 25-character comparison never matched. The short form is also accepted in case
	// another Windows build does cut them.
	const wanted = processName.trim().toLowerCase();
	// Linux cuts a program's short name (comm) to 15 characters.
	const cut = platform.id === "windows" ? 25 : 15;
	return names.has(wanted) || (wanted.length > cut && names.has(wanted.slice(0, cut)));
}

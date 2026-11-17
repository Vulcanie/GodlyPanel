import { win32 } from "./win32.js";
import { linux } from "./linux.js";

// The one place that asks which operating system the panel runs on. Everything OS-specific (listing and stopping
// processes, starting a server, data-folder permissions, paths) lives in win32.js / linux.js behind the same interface;
// services call `platform.<thing>` and never check process.platform themselves.

const IMPLEMENTATIONS = { win32, linux };

/** The implementation for a Node `process.platform` value (macOS and others get the Linux one: POSIX signals, /proc-less scan returns null). */
export function forPlatform(name) {
	return IMPLEMENTATIONS[name] ?? linux;
}

// GHP_PLATFORM=win32 makes a non-Windows machine behave as Windows (the test lane that runs the Windows code paths
// against stand-in tools); it is read on every call so a test that sets it late still takes effect.
let forced = null;
const detect = () => forPlatform(process.env.GHP_PLATFORM || process.platform);

/** For tests: run as another OS. Pass null to go back to the real one. */
export function setPlatformForTests(nameOrImpl) {
	forced = nameOrImpl ? (typeof nameOrImpl === "string" ? forPlatform(nameOrImpl) : nameOrImpl) : null;
}

// A live binding the services can call through: `platform.terminate(...)` always reaches the current implementation.
export const platform = new Proxy(
	{},
	{
		get: (_t, key) => (forced ?? detect())[key],
		has: (_t, key) => key in (forced ?? detect()),
	},
);

/** True on Windows. Use `platform.id` / `platform.features` where possible; this is for code that must branch by OS name. */
export const isWindows = () => (forced ?? detect()).id === "windows";

/** What GET /api/platform reports. */
export function describePlatform() {
	const cur = forced ?? detect();
	return { id: cur.id, features: { ...cur.features } };
}

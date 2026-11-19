import { getProxyKey, reloadProxyKey } from "../config/secretsStore.js";

// Node's side of backups, schedules, storage and metrics when `godlyd` owns them (GP_OPS_OWNER=rust, ADR-014). The daemon answers the
// routes and runs the timers; the few things Node itself still starts (a Discord backup, forgetting a deleted server) go through the
// loopback internal API, and this file is the only place that speaks `/internal/ops`.

/** The ops flag, read on every call so a test can change it. It needs the process and content owners as well (godlyd refuses to start otherwise). */
export const opsRustOwned = () => process.env.GP_OPS_OWNER === "rust";

const base = () => `http://127.0.0.1:${process.env.GP_INTERNAL_PORT || 8767}`;
const enc = encodeURIComponent;
/** A backup of a large world can take many minutes; the call waits for the answer. */
const BACKUP_MS = 2 * 60 * 60 * 1000;

async function call(method, path, body, timeoutMs = 10_000) {
	let res;
	try {
		res = await fetch(`${base()}${path}`, {
			method,
			headers: { "x-gp-proxy-key": getProxyKey() || reloadProxyKey() || "", ...(body === undefined ? {} : { "content-type": "application/json" }) },
			body: body === undefined ? undefined : JSON.stringify(body),
			signal: AbortSignal.timeout(timeoutMs),
		});
	} catch (e) {
		const err = new Error(`The panel daemon (godlyd) is not answering: ${e.message}`);
		err.status = 503;
		err.code = "engine_unreachable";
		throw err;
	}
	let json = null;
	try {
		json = await res.json();
	} catch {
		// An empty or non-JSON body is reported by status below.
	}
	if (!res.ok) {
		const err = new Error(json?.error ?? `The panel daemon answered ${res.status}.`);
		err.status = res.status;
		if (json?.code) err.code = json.code;
		throw err;
	}
	return json ?? {};
}

export const ops = {
	/** Takes a backup and waits for it. Resolves to the record, or `{skipped, reason}`. */
	createBackup: (name, { kind = "manual", reason = null, mode = null } = {}) =>
		call("POST", `/internal/ops/backups/${enc(name)}`, { kind, reason, mode }, BACKUP_MS),

	/** Drops a deleted server from every schedule and removes its metrics history. */
	forgetServer: (name) => call("POST", `/internal/ops/forget/${enc(name)}`, {}),
};

/** The loopback call, for the other daemon-owned areas (integrations, ADR-015) that share this key and port. */
export { call as internalCall };

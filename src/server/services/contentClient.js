import { getProxyKey, reloadProxyKey } from "../config/secretsStore.js";

// Node's side of the server list when `godlyd` owns it (GP_CONTENT_OWNER=rust, ADR-013). Adding, changing and removing a server go
// through the daemon's loopback internal API; this file is the only place that speaks `/internal/servers`. Reads stay on
// servers.json, which the daemon keeps in the same shape. Nothing here imports other services.

/** The content flag, read on every call so a test can change it. `node` (the default) keeps the file in Node's hands. */
export const contentRustOwned = () => process.env.GP_CONTENT_OWNER === "rust";

const base = () => `http://127.0.0.1:${process.env.GP_INTERNAL_PORT || 8767}`;

const SHORT_MS = 10_000;

/** Calls the internal API. Failures carry the daemon's status (and code, if it gave one) like any other error here. */
async function call(method, path, body, { timeoutMs = SHORT_MS } = {}) {
	let res;
	try {
		res = await fetch(`${base()}${path}`, {
			method,
			headers: { "x-gp-proxy-key": getProxyKey() || reloadProxyKey() || "", ...(body === undefined ? {} : { "content-type": "application/json" }) },
			body: body === undefined ? undefined : JSON.stringify(body),
			signal: AbortSignal.timeout(timeoutMs),
		});
	} catch (e) {
		const err = new Error(`The process engine (godlyd) is not answering: ${e.message}`);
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
		const err = new Error(json?.error ?? `The content owner (godlyd) answered ${res.status}.`);
		err.status = res.status;
		if (json?.code) err.code = json.code;
		throw err;
	}
	return json ?? {};
}

const enc = encodeURIComponent;

export const client = {
	/** Every server, in file order. */
	list: async () => (await call("GET", "/internal/servers")).servers ?? [],

	/** The server with this name, or null when there is none. */
	get: async (name) => {
		try {
			return (await call("GET", `/internal/servers/${enc(name)}`)).server ?? null;
		} catch (e) {
			if (e.status === 404) return null;
			throw e;
		}
	},

	/** Adds one server; throws with status 409 when the name is taken. Resolves to the entry as written. */
	add: async (entry) => (await call("POST", "/internal/servers", entry)).server,

	/** Adds several in one write. Names already taken are skipped; a bad entry refuses the whole batch (400). */
	addMany: async (entries) => (await call("POST", "/internal/servers/bulk", { entries })).added ?? [],

	/** Merges `patch` into the server. 404 when there is no such server, 409 when the new name is taken. */
	update: async (name, patch) => (await call("PATCH", `/internal/servers/${enc(name)}`, patch)).server,

	/** Removes the server. 404 when there is no such server. */
	remove: async (name) => {
		await call("DELETE", `/internal/servers/${enc(name)}`);
	},
};

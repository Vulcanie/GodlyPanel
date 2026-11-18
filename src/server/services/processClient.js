import { getProxyKey, reloadProxyKey } from "../config/secretsStore.js";

// Node's side of the process engine when `godlyd` owns it (GP_PROCESS_OWNER=rust, ADR-012). Everything that starts, stops, watches or
// locks a server goes through the loopback internal API instead of being done here; this file is the only place that speaks it.
// Nothing here imports other services, so the modules that gate on it (serverControl, serverOps, sseHub, ...) can all use it.

export const rustOwned = () => process.env.GP_PROCESS_OWNER === "rust";

const base = () => `http://127.0.0.1:${process.env.GP_INTERNAL_PORT || 8767}`;

const SHORT_MS = 10_000;
const LONG_MS = 180_000; // a stop waits for the game to close

/** Calls the internal API. Failures carry the daemon's status (and code / op for a busy server) like any other error here. */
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
		const err = new Error(json?.error ?? `The process engine answered ${res.status}.`);
		err.status = res.status;
		if (json?.code) err.code = json.code;
		if (json?.op) err.op = json.op;
		throw err;
	}
	return json ?? {};
}

const enc = encodeURIComponent;
const post = (name, action, body = {}, opts) => call("POST", `/internal/process/${enc(name)}/${action}`, body, opts);

export const client = {
	health: () => call("GET", "/internal/health"),
	snapshot: () => call("GET", "/internal/snapshot"),
	feed: (after) => call("GET", `/internal/feed?after=${after}`),

	start: (name) => post(name, "start", {}, { timeoutMs: LONG_MS }),
	stop: (name) => post(name, "stop", {}, { timeoutMs: LONG_MS }),
	poll: (name) => post(name, "poll"),
	forget: (name) => post(name, "forget"),
	resetRecovery: (name) => post(name, "reset-recovery"),
	rcon: async (name, command) => (await post(name, "rcon", { command }, { timeoutMs: 20_000 })).response,
	broadcast: (name, message) => post(name, "broadcast", { message }),
	state: (name, seenOnline = false) => call("GET", `/internal/process/${enc(name)}/state?seenOnline=${seenOnline}`),

	acquire: async (name, op, waitMs = 0) => (await call("POST", "/internal/ops/acquire", { name, op, wait: waitMs }, { timeoutMs: SHORT_MS + waitMs })).token,
	renew: (token) => call("POST", "/internal/ops/renew", { token }),
	release: (token) => call("POST", "/internal/ops/release", { token }),
	label: (token, op) => call("POST", "/internal/ops/label", { token, op }),
	cancel: (name) => call("POST", "/internal/ops/cancel", { name }),

	publish: (payload, audience) => call("POST", "/internal/events", { payload, ...(audience ? { audience } : {}) }),
	dropStreams: (target) => call("POST", "/internal/streams/drop", target),
};

// --- What the daemon last said, kept so the synchronous code that used to read Node's own tables still can. ---------------------

let mirror = { statuses: {}, ops: {}, recovery: {}, intent: {}, streams: 0, at: 0 };
let reachable = false;

/** Fetches the daemon's snapshot into the mirror. Returns it, or null when the daemon can't be reached (the mirror is kept). */
export async function refreshMirror() {
	try {
		mirror = await client.snapshot();
		reachable = true;
		return mirror;
	} catch (e) {
		if (reachable) console.warn(`[process] Lost contact with godlyd: ${e.message}`);
		reachable = false;
		return null;
	}
}

export const mirrored = () => mirror;
export const engineReachable = () => reachable;
export const remoteOps = () => mirror.ops ?? {};
export const remoteRecovery = (name) => mirror.recovery?.[name] ?? { gaveUp: false, restartsInWindow: 0, unresponsive: false, seenUp: false };
export const remoteIntent = (name) => mirror.intent?.[name] ?? null;
export const remoteStreamCount = () => Number(mirror.streams) || 0;

// --- Activity the daemon wrote (crashes, automatic restarts) is handed to Node's own listeners (notifier, Discord). ---------------

let feedSeq = 0;
let feedStarted = false;

/** Pulls new activity from the daemon and passes each event to `ingest`. A first call skips what happened before this process began. */
export async function pumpFeed(ingest) {
	try {
		if (!feedStarted) {
			feedSeq = (await client.feed(2 ** 31)).last ?? 0;
			feedStarted = true;
			return;
		}
		const { events, last } = await client.feed(feedSeq);
		// The daemon restarted and numbers from 1 again: start over rather than waiting for it to pass the old number.
		if ((last ?? 0) < feedSeq) {
			feedSeq = 0;
			return;
		}
		for (const { seq, event } of events) {
			feedSeq = Math.max(feedSeq, seq);
			try {
				ingest(event);
			} catch (e) {
				console.warn("[process] An activity listener failed:", e.message);
			}
		}
		feedSeq = Math.max(feedSeq, last ?? 0);
	} catch {
		// The daemon is down or restarting; the next tick tries again.
	}
}

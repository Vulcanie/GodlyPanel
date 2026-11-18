import { broadcastLocal } from "./sseHub.js";
import { client, rustOwned, remoteOps } from "./processClient.js";

// One job at a time per server. A backup, a restart, an update and a delete all
// touch the same files and processes, and two of them at once is how a world gets
// corrupted: a restore while a backup is being read, a delete during an update.
//
// Interactive requests are refused when the server is busy (the person can just
// try again); scheduled work waits its turn.
//
// When the daemon owns the process engine (GP_PROCESS_OWNER=rust) the lock itself is its: each job here holds a lease on it, renewed
// while the job runs, so a restart the daemon does on its own and a backup started here exclude each other. The table below then
// only orders this process's own jobs and remembers their labels; the daemon announces the changes to the browsers itself.

const active = new Map(); // server name -> { op, since }
const waiting = new Map(); // server name -> [() => void]

export class BusyError extends Error {
	constructor(name, op) {
		super(`${name} is busy (${op}). Try again when it has finished.`);
		this.status = 409;
		this.code = "server_busy";
		this.op = op;
	}
}

const RENEW_MS = 15_000;
const LEASE_WAIT_MS = 30_000;

// Takes the daemon's lock for a job already entered in `active`, keeping it alive until `dropLease`. A busy answer becomes BusyError.
async function takeLease(name, op, entry, wait) {
	for (;;) {
		try {
			entry.token = await client.acquire(name, op, wait ? LEASE_WAIT_MS : 0);
			break;
		} catch (e) {
			if (e.code !== "server_busy") throw e;
			if (!wait) throw new BusyError(name, e.op ?? op);
		}
	}
	entry.renew = setInterval(() => {
		client
			.renew(entry.token)
			.then((r) => {
				if (r?.cancelled) entry.cancelled = true;
			})
			.catch(() => {});
	}, RENEW_MS);
	entry.renew.unref?.();
}

async function dropLease(name, entry) {
	clearInterval(entry.renew);
	if (!entry.token) return;
	await client.release(entry.token).catch(() => {});
	// The snapshot we hold still shows the job for a moment; don't let it look busy until the next one arrives.
	delete remoteOps()[name];
}

const holder = (name) => active.get(name)?.op ?? (rustOwned() ? remoteOps()[name]?.op : undefined) ?? null;

function announce(name) {
	broadcastLocal({ type: "server_operation", serverName: name, operation: active.get(name)?.op ?? null });
}

/** The operation running on a server right now (e.g. "backup", "restart"), or null. */
export function currentOperation(name) {
	return holder(name);
}

export function allOperations() {
	const remote = rustOwned() ? Object.entries(remoteOps()).map(([name, { op, since }]) => [name, { op, since }]) : [];
	return { ...Object.fromEntries(remote), ...Object.fromEntries([...active].map(([name, { op, since }]) => [name, { op, since }])) };
}

/**
 * Run `fn` holding the server's lock.
 * @param {object} [options]
 * @param {boolean} [options.wait]  queue behind whatever is running instead of refusing
 */
export async function runOperation(name, op, fn, { wait = false } = {}) {
	while (active.has(name)) {
		if (!wait) throw new BusyError(name, active.get(name).op);
		await new Promise((resolve) => {
			const queue = waiting.get(name) ?? [];
			queue.push(resolve);
			waiting.set(name, queue);
		});
	}
	const entry = { op, since: Date.now() };
	active.set(name, entry);
	try {
		if (rustOwned()) await takeLease(name, op, entry, wait);
	} catch (err) {
		await dropLease(name, entry);
		active.delete(name);
		waiting.get(name)?.shift()?.();
		throw err;
	}
	announce(name);
	try {
		return await fn();
	} finally {
		await dropLease(name, entry);
		active.delete(name);
		announce(name);
		const next = waiting.get(name)?.shift();
		if (next) next();
	}
}

/**
 * Ask whatever holds the lock to stop waiting. Only waiting can be cancelled (for a
 * server to come online), never a copy or a restore half-done. Returns whether
 * there was something to cancel.
 */
export function cancelOperation(name) {
	const entry = active.get(name);
	if (rustOwned()) {
		// Also covers a job only the daemon knows about (its own automatic restart).
		const known = entry || remoteOps()[name];
		if (!known) return false;
		client.cancel(name).catch(() => {});
		if (entry) entry.cancelled = true;
		return true;
	}
	if (!entry) return false;
	entry.cancelled = true;
	return true;
}

export const isCancelled = (name) => Boolean(active.get(name)?.cancelled);

/** Resolve once the server's lock is free, or after `ms`. */
export async function waitUntilIdle(name, ms = 15_000) {
	const deadline = Date.now() + ms;
	while (holder(name) && Date.now() < deadline) await new Promise((r) => setTimeout(r, 100));
	return !holder(name);
}

/** Change what the lock holder is described as (e.g. "stopping" -> "backup"), without releasing it. */
export function setOperationLabel(name, op) {
	const entry = active.get(name);
	if (!entry || entry.op === op) return;
	entry.op = op;
	if (entry.token) client.label(entry.token, op).catch(() => {});
	announce(name);
}

/**
 * Like runOperation, for work that should answer the caller early and carry on:
 * `work` receives a `report(value)` function; the returned promise settles with
 * the first reported value (or `work`'s result if it never reports) and the lock
 * is held until `work` finishes. Refuses immediately if the server is busy.
 */
export function runDetached(name, op, work) {
	if (active.has(name)) throw new BusyError(name, active.get(name).op);
	const entry = { op, since: Date.now() };
	active.set(name, entry);
	announce(name);
	return new Promise((resolve, reject) => {
		let answered = false;
		const report = (value) => {
			if (answered) return;
			answered = true;
			resolve(value);
		};
		Promise.resolve()
			.then(async () => {
				// A busy answer from the daemon arrives before anything has been reported, so the caller still gets the refusal.
				if (rustOwned()) await takeLease(name, op, entry, false);
				return work(report);
			})
			.then(report, (err) => {
				if (!answered) {
					answered = true;
					reject(err);
				} else {
					console.warn(`[ops] ${name} ${op} finished with an error: ${err.message}`);
				}
			})
			.finally(async () => {
				await dropLease(name, entry);
				active.delete(name);
				announce(name);
				waiting.get(name)?.shift()?.();
			});
	});
}

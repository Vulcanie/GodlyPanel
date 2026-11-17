import crypto from "node:crypto";
import { getProxyKey, reloadProxyKey } from "../config/secretsStore.js";

// Trusted identity forwarding (ADR-010). When `godlyd` sits in front of this process it signs people in itself, so this process
// is told who is asking instead of looking at the cookie. The headers are honoured only when:
//   - GP_TRUSTED_PROXY=1 is set (otherwise nothing here has any effect),
//   - the connection comes from this machine, and
//   - x-gp-proxy-key matches the install's secret, compared in constant time.
// Anything else is ignored, so a forged header from the network buys nothing.

export const IDENTITY_HEADER = "x-gp-identity";
export const KEY_HEADER = "x-gp-proxy-key";

const RELOAD_EVERY_MS = 2000;
let lastReload = 0;

export const trustedProxyEnabled = () => process.env.GP_TRUSTED_PROXY === "1";

const digest = (value) => crypto.createHash("sha256").update(String(value)).digest();
const sameSecret = (a, b) => crypto.timingSafeEqual(digest(a), digest(b));

function isLoopback(raw) {
	if (!raw) return false;
	let ip = String(raw).trim();
	if (ip.toLowerCase().startsWith("::ffff:") && ip.includes(".")) ip = ip.slice(7);
	return ip === "127.0.0.1" || ip === "::1";
}

const isPlainObject = (v) => v !== null && typeof v === "object" && !Array.isArray(v);

/** The forwarded identity as a req.user, or null when it is malformed. */
export function parseIdentity(raw) {
	let data;
	try {
		data = JSON.parse(raw);
	} catch {
		return null;
	}
	if (!isPlainObject(data)) return null;
	const { id, username, role, servers, serverRoles, sid } = data;
	if (typeof id !== "string" || !id || typeof username !== "string" || typeof role !== "string" || !role) return null;
	if (servers != null && !(Array.isArray(servers) && servers.every((s) => typeof s === "string"))) return null;
	if (serverRoles != null && !isPlainObject(serverRoles)) return null;
	return {
		sid: typeof sid === "string" && sid ? sid : null,
		user: { id, username, role, servers: servers ?? null, serverRoles: serverRoles ?? null },
	};
}

function keyMatches(provided, { getKey, reloadKey, now }) {
	const expected = getKey();
	if (expected && sameSecret(provided, expected)) return true;
	// `godlyd` may have created the key after this process loaded its secrets. Look again, but not on every request.
	if (now - lastReload < RELOAD_EVERY_MS) return false;
	lastReload = now;
	const fresh = reloadKey();
	return Boolean(fresh) && sameSecret(provided, fresh);
}

/**
 * Who `godlyd` says is asking: { user, sid }, or null when trust mode is off, the connection isn't local, the key is wrong or
 * missing, or there is no usable identity. The two lookups are injectable for tests.
 */
export function forwardedIdentity(req, { getKey = getProxyKey, reloadKey = reloadProxyKey, now = Date.now() } = {}) {
	if (!trustedProxyEnabled()) return null;
	const raw = req.headers[IDENTITY_HEADER];
	const provided = req.headers[KEY_HEADER];
	if (typeof raw !== "string" || typeof provided !== "string" || !provided) return null;
	if (!isLoopback(req.socket?.remoteAddress)) return null;
	if (!keyMatches(provided, { getKey, reloadKey, now })) return null;
	return parseIdentity(raw);
}

/** Test hook: forget when the key was last re-read. */
export const resetTrustedProxyForTests = () => {
	lastReload = 0;
};

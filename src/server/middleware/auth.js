import jwt from "jsonwebtoken";
import { getSecrets } from "../config/secretsStore.js";
import { getById } from "../data/userStore.js";
import { createSession, findSession, touchSession, revokeSession } from "../services/sessionStore.js";
import { isKnownRole, permissionsFor } from "../data/roleStore.js";
import { forwardedIdentity } from "./trustedProxy.js";

const COOKIE_NAME = "gp_session";
const TOKEN_TTL_SECONDS = 7 * 24 * 60 * 60;

// A cookie rather than an Authorization header, because the live-update
// endpoint is an EventSource and the browser API gives no way to set headers
// on it. That single constraint is why the original panel left every GET
// unauthenticated. Same-origin now, so a cookie is sent automatically and
// every route — SSE included — can be behind real auth.
//
// Not marked Secure: this is plain HTTP on a LAN. That is a deliberate,
// documented limitation of v1, paired with refusing non-LAN connections.
function cookieOptions({ secure = false } = {}) {
	return {
		httpOnly: true,
		secure,
		sameSite: "strict",
		path: "/",
		maxAge: TOKEN_TTL_SECONDS * 1000,
	};
}

/** One cookie, parsed by hand — not worth a dependency (or its CVE surface). */
function readSessionCookie(req) {
	const header = req.headers.cookie;
	if (!header) return null;
	for (const part of header.split(";")) {
		const eq = part.indexOf("=");
		if (eq === -1) continue;
		if (part.slice(0, eq).trim() === COOKIE_NAME) {
			// A malformed escape throws, and this runs on every request — one bad
			// cookie would otherwise turn every page, the login screen included,
			// into a 500 until the browser dropped it.
			try {
				return decodeURIComponent(part.slice(eq + 1).trim());
			} catch {
				return null;
			}
		}
	}
	return null;
}

/** Whether this request came in over https (through the tunnel), so the cookie can be marked Secure. */
export const isSecureRequest = (req) => req.headers["x-forwarded-proto"] === "https" || Boolean(req.headers["cf-ray"]);

/**
 * Sign someone in: make the record of it and hand the browser a token that points at the record.
 * `req` is what the record says about where from; `via` says which door.
 */
export function issueSession(res, user, { secure = false, req = null, via = "panel" } = {}) {
	const expiresAt = Date.now() + TOKEN_TTL_SECONDS * 1000;
	const sid = createSession({
		user,
		ip: req ? clientAddress(req) : "",
		userAgent: req?.headers?.["user-agent"] ?? "",
		via,
		expiresAt,
	});
	const token = jwt.sign({ sub: user.id, u: user.username, role: user.role, sv: user.sessionVersion, sid }, getSecrets().jwtSecret, {
		expiresIn: TOKEN_TTL_SECONDS,
		algorithm: "HS256",
	});
	res.cookie(COOKIE_NAME, token, cookieOptions({ secure }));
	return token;
}

export function clearSession(res) {
	res.clearCookie(COOKIE_NAME, { path: "/" });
}

/** Sign out: end this browser's sign-in (the record, and its live streams), and forget the cookie. */
export function endSession(req, res) {
	if (req.sid) revokeSession(req.sid);
	clearSession(res);
}

/**
 * Resolves the caller into req.user, or leaves it null. Never responds — route
 * guards decide what to do about it.
 *
 * The role is re-read from the store rather than trusted from the token, and
 * the token's sessionVersion must still match. That's what makes a demotion,
 * a disable, or a password change take effect immediately instead of whenever
 * the token happens to expire.
 */
export function attachUser(req, res, next) {
	req.user = null;
	// Behind `godlyd` (ADR-010): it has already signed the person in, and says so. Without a valid forwarded identity this falls
	// through to the cookie, so the panel still works when reached directly.
	const forwarded = forwardedIdentity(req);
	if (forwarded) {
		req.sid = forwarded.sid;
		req.user = forwarded.user;
		return next();
	}
	const token = readSessionCookie(req);
	if (!token) return next();

	let payload;
	try {
		payload = jwt.verify(token, getSecrets().jwtSecret, { algorithms: ["HS256"] });
	} catch {
		return next();
	}

	const user = getById(payload.sub);
	if (!user || user.disabled || user.sessionVersion !== payload.sv) {
		clearSession(res);
		return next();
	}

	let sid = payload.sid;
	if (sid) {
		// A sign-in that has been ended from the Sessions list, or by signing out everywhere, stops working at once.
		const record = findSession(sid);
		if (!record || record.userId !== user.id) {
			clearSession(res);
			return next();
		}
		touchSession(record, clientAddress(req));
	} else {
		// Signed in before sessions existed: give that sign-in a record, and the browser a token that points at it, for the rest of
		// the time it had left. Nobody is signed out by the upgrade.
		const expiresAt = payload.exp * 1000;
		sid = createSession({ user, ip: clientAddress(req), userAgent: req.headers["user-agent"] ?? "", via: "panel", expiresAt });
		const upgraded = jwt.sign({ sub: user.id, u: user.username, role: user.role, sv: user.sessionVersion, sid }, getSecrets().jwtSecret, {
			expiresIn: Math.max(60, payload.exp - Math.floor(Date.now() / 1000)),
			algorithm: "HS256",
		});
		res.cookie(COOKIE_NAME, upgraded, { ...cookieOptions({ secure: isSecureRequest(req) }), maxAge: Math.max(60, expiresAt - Date.now()) });
	}

	req.sid = sid;
	req.user = { id: user.id, username: user.username, role: user.role, servers: user.servers ?? null, serverRoles: user.serverRoles ?? null };
	next();
}

export function requireRole(...roles) {
	return (req, res, next) => {
		if (!req.user) {
			return res.status(401).json({ error: "Sign in required.", code: "unauthenticated" });
		}
		if (!roles.includes(req.user.role)) {
			return res
				.status(403)
				.json({ error: "You don't have access to that.", code: "forbidden" });
		}
		next();
	};
}

// Anyone signed in whose role still exists may look: a role that was deleted while its holder still had it is refused, the same as
// an unknown one, so a removed role can't keep anyone in.
export function requireViewer(req, res, next) {
	if (!req.user) return res.status(401).json({ error: "Sign in required.", code: "unauthenticated" });
	if (!isKnownRole(req.user.role)) return res.status(403).json({ error: "You don't have access to that.", code: "forbidden" });
	next();
}

// True when a role grants at least one permission. Admin's null means everything, which counts.
function grantsSomething(roleId) {
	const granted = permissionsFor(roleId);
	return granted === null || granted.size > 0;
}

// Whether the user may act on at least one server: through their own role, or through a per-server role. The per-server
// "admin" entry is skipped, as it is everywhere else (see permissions.js), so it can't be used to get past this.
function operatesSomewhere(user) {
	if (grantsSomething(user.role)) return true;
	const serverRoles = user.serverRoles;
	if (!serverRoles || typeof serverRoles !== "object") return false;
	return Object.values(serverRoles).some((roleId) => typeof roleId === "string" && roleId !== "admin" && grantsSomething(roleId));
}

// Lets through anyone who could do something beyond looking. Each route still names the permission it needs, so this is only the
// first gate. A guest with nothing (and no per-server role) is refused here.
export function requireOperator(req, res, next) {
	if (!req.user) return res.status(401).json({ error: "Sign in required.", code: "unauthenticated" });
	if (!operatesSomewhere(req.user)) return res.status(403).json({ error: "You don't have access to that.", code: "forbidden" });
	next();
}

/**
 * First-run setup is restricted to the machine itself. Without this, on a
 * shared network the first person to reach the panel could claim the admin
 * account before the owner does.
 */
export function loopbackOnly(req, res, next) {
	const addr = normaliseIp(req.socket.remoteAddress);
	if (addr === "127.0.0.1" || addr === "::1") return next();
	return res.status(403).json({
		error: "Initial setup can only be completed on the computer running GodlyPanel.",
		code: "setup_local_only",
	});
}

/**
 * Who is asking, for counting wrong guesses. Normally the connection's own address; on the community
 * listener, where every visitor arrives from the tunnel on this PC, the visitor's address as Cloudflare reported it.
 */
export const clientAddress = (req) => req.communityClientIp ?? normaliseIp(req.socket.remoteAddress);

/** ::ffff:192.168.1.5 -> 192.168.1.5, and strip any %scope suffix. */
export function normaliseIp(raw) {
	if (!raw) return "";
	let ip = String(raw).trim();
	const scope = ip.indexOf("%");
	if (scope !== -1) ip = ip.slice(0, scope);
	if (ip.toLowerCase().startsWith("::ffff:") && ip.includes(".")) {
		ip = ip.slice(7);
	}
	return ip;
}

export { COOKIE_NAME };

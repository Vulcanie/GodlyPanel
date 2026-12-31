import fs from "node:fs";
import path from "node:path";
import { GUEST, removeDir, serverEntry } from "./instance.js";

// Golden fixtures: recorded request/response pairs from the Node panel. A Rust rewrite must return the same JSON for the same
// requests (field order and error shapes included). record() runs SCENARIO against a started instance; the recorder script
// writes the result to tests/fixtures/golden, and tests/api/golden.test.js checks a fresh run against it.

const CUSTOM = "Golden Custom";
const MINECRAFT = "Golden Minecraft";
const enc = (name) => encodeURIComponent(name);

// Headers worth pinning. Anything else (Date, ETag, Content-Length, Connection, X-Powered-By) varies or is not part of the contract.
const KEPT_HEADERS = ["cache-control", "content-security-policy", "content-type", "referrer-policy", "set-cookie", "strict-transport-security", "x-content-type-options", "x-frame-options"];

const escapeRegExp = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const flags = process.platform === "win32" ? "gi" : "g"; // Windows paths are case-insensitive

/** The forms a folder path takes inside a response: plain, forward-slashed, and JSON-escaped (inside a string that holds JSON). */
function dirForms(dir) {
	const plain = dir.replace(/[\\/]+$/, "");
	const forms = [plain.replace(/\\/g, "\\\\"), plain, plain.replace(/\\/g, "/")];
	return [...new Set(forms)];
}

// Anything volatile in a value is replaced by a placeholder; the rest is kept exactly, so a changed field still shows up.
const VOLATILE_KEY = /(At|Time|Ms|Sec|Seconds|Ts|Timestamp|Epoch|uptime|pid|port|freeBytes)$/i;
const ISO = /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?/g;
const UUID = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;
const TOKEN = /[A-Za-z0-9_-]{32,}/g;

function normalizeString(text, ctx) {
	let out = text;
	if (ctx.base) out = out.split(ctx.base).join("<BASE>");
	for (const form of dirForms(ctx.dir)) out = out.replace(new RegExp(escapeRegExp(form), flags), "<DATA_DIR>");
	return out
		.replace(ISO, "<TIMESTAMP>")
		.replace(UUID, "<UUID>")
		.replace(TOKEN, "<TOKEN>")
		// The panel's port is picked at random for each instance; a bare copy of it in a message is volatile too.
		.replace(new RegExp(`\\b${ctx.port}\\b`, "g"), "<PORT>");
}

/**
 * A deep copy of `value` with volatile parts replaced. Key order is kept.
 * @param {any} value
 * @param {{ dir: string, base: string, port: number }} ctx  the instance's folder, base URL and port
 */
export function normalize(value, ctx, key = "") {
	if (typeof value === "string") return normalizeString(value, ctx);
	if (typeof value === "number") return VOLATILE_KEY.test(key) || Math.abs(value) > 1e11 ? "<NUM>" : value;
	if (Array.isArray(value)) return value.map((v) => normalize(v, ctx, key));
	if (value && typeof value === "object") {
		const out = {};
		for (const [k, v] of Object.entries(value)) out[k] = normalize(v, ctx, k);
		return out;
	}
	return value;
}

/** What is only there on a machine with Tailscale or a Cloudflare tunnel set up is no part of the shape. */
function anyMachine(body) {
	if (!body || typeof body !== "object" || Array.isArray(body)) return body;
	const { detectedTunnel, ...out } = body;
	if (out.tailscale) out.tailscale = { installed: out.tailscale.installed };
	if (out.cloudflared) {
		const { source, ...cloudflared } = out.cloudflared;
		out.cloudflared = cloudflared;
	}
	return out;
}

/**
 * The same structure with every leaf replaced by its type name. An array becomes the shape of its first element,
 * or [] when empty. For endpoints whose values change every time (CPU, memory, operations in flight).
 */
export function shapeOf(value) {
	if (value === null) return "null";
	if (Array.isArray(value)) return value.length ? [shapeOf(value[0])] : [];
	if (typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, shapeOf(v)]));
	return typeof value;
}

// The server folders sit next to the instance's data folder, not inside it: the panel refuses to browse its own data (files/list).
const fixtureRoot = (dir) => `${dir}-servers`;

/** Removes the server folders FIXTURE_SERVERS made for `dir`. Call it after the instance is stopped. */
export function removeFixtureServers(dir) {
	removeDir(fixtureRoot(dir));
}

/** The two fixture servers, both stopped. Their folders get a few files so files/list and the Minecraft endpoints have something to read. */
export function FIXTURE_SERVERS(dir) {
	const root = fixtureRoot(dir);
	const custom = path.join(root, "golden-custom");
	const minecraft = path.join(root, "golden-minecraft");
	fs.mkdirSync(path.join(custom, "config"), { recursive: true });
	fs.writeFileSync(path.join(custom, "readme.txt"), "hello\n");
	fs.writeFileSync(path.join(custom, "config", "settings.ini"), "[Server]\nName=golden\n");
	fs.mkdirSync(minecraft, { recursive: true });
	fs.writeFileSync(
		path.join(minecraft, "server.properties"),
		"server-port=25565\nmax-players=20\nmotd=A golden test world\nonline-mode=true\nop-permission-level=4\n",
	);
	// No processName on either: neither is running, so the status endpoints answer "stopped" without a process to look for.
	return [
		serverEntry(custom, { name: CUSTOM, type: "custom" }),
		serverEntry(minecraft, { name: MINECRAFT, type: "minecraft", rconPort: 25575 }),
	];
}

const mc = (suffix = "") => ({ method: "GET", url: `/api/server/${enc(MINECRAFT)}${suffix}` });

/**
 * The requests to record, in order. `as` picks the caller: admin (the instance's own session), guest (the viewer account),
 * or anon (no cookie). `mode: "shape"` keeps only the structure of the response, for values that change between runs.
 */
export const SCENARIO = [
	{ name: "setup-status", as: "anon", method: "GET", url: "/api/setup/status" },
	{ name: "anon-me", as: "anon", method: "GET", url: "/api/auth/me" },
	{ name: "anon-status", as: "anon", method: "GET", url: "/api/status" },
	{ name: "login-wrong-password", as: "anon", method: "POST", url: "/api/auth/login", body: { username: "admin", password: "not-the-password" } },

	{ name: "me", as: "admin", method: "GET", url: "/api/auth/me" },
	{ name: "preferences", as: "admin", method: "GET", url: "/api/auth/preferences" },
	{ name: "sessions", as: "admin", method: "GET", url: "/api/auth/sessions" },
	{ name: "users", as: "admin", method: "GET", url: "/api/users" },
	{ name: "roles", as: "admin", method: "GET", url: "/api/roles" },
	{ name: "settings", as: "admin", method: "GET", url: "/api/settings" },
	// Host-specific (Tailscale tailnet, IPs, this machine's network): shape only, so no machine's details are committed.
	{ name: "settings-access", as: "admin", method: "GET", url: "/api/settings/access", mode: "shape" },
	{ name: "settings-servers", as: "admin", method: "GET", url: "/api/settings/servers" },
	{ name: "settings-checklist", as: "admin", method: "GET", url: "/api/settings/checklist" },
	{ name: "settings-backup-destinations", as: "admin", method: "GET", url: "/api/settings/backup-destinations" },
	{ name: "settings-server-locations", as: "admin", method: "GET", url: "/api/settings/server-locations" },
	{ name: "settings-discord-bot", as: "admin", method: "GET", url: "/api/settings/discord-bot" },
	{ name: "status", as: "admin", method: "GET", url: "/api/status" },
	{ name: "status-latest", as: "admin", method: "GET", url: "/api/status/latest" },
	{ name: "operations", as: "admin", method: "GET", url: "/api/operations", mode: "shape" },
	{ name: "activity", as: "admin", method: "GET", url: "/api/activity" },
	{ name: "ports", as: "admin", method: "GET", url: "/api/ports" },
	{ name: "presets", as: "admin", method: "GET", url: "/api/presets" },
	{ name: "templates", as: "admin", method: "GET", url: "/api/templates" },
	{ name: "schedules", as: "admin", method: "GET", url: "/api/schedules" },
	{ name: "appearance", as: "admin", method: "GET", url: "/api/appearance" },
	// Shows the tunnel found on this machine (its name, hostnames and credential paths under the user's profile): shape only.
	{ name: "community", as: "admin", method: "GET", url: "/api/community", mode: "shape" },
	{ name: "my-servers", as: "admin", method: "GET", url: "/api/my-servers" },
	{ name: "system-stats", as: "admin", method: "GET", url: "/api/system-stats", mode: "shape" },
	{ name: "server-stats", as: "admin", method: "GET", url: "/api/server-stats", mode: "shape" },
	{ name: "storage", as: "admin", method: "GET", url: "/api/storage", mode: "shape" },
	{ name: "metrics-system", as: "admin", method: "GET", url: "/api/metrics/system", mode: "shape" },

	{ name: "custom-server", as: "admin", method: "GET", url: `/api/server/${enc(CUSTOM)}` },
	{ name: "custom-files-list", as: "admin", method: "GET", url: `/api/server/${enc(CUSTOM)}/files/list` },
	{ name: "config-custom", as: "admin", method: "GET", url: `/api/config/${enc(CUSTOM)}` },
	{ name: "minecraft-server", as: "admin", ...mc() },
	{ name: "minecraft-overview", as: "admin", ...mc("/overview") },
	{ name: "minecraft-backups", as: "admin", ...mc("/backups") },
	{ name: "minecraft-checklist", as: "admin", ...mc("/checklist") },
	{ name: "minecraft-history", as: "admin", ...mc("/history") },
	{ name: "minecraft-options", as: "admin", ...mc("/options") },
	{ name: "minecraft-motd", as: "admin", ...mc("/motd") },
	{ name: "minecraft-network", as: "admin", ...mc("/network"), mode: "shape" },
	{ name: "minecraft-mods", as: "admin", ...mc("/mods") },
	{ name: "minecraft-files-list", as: "admin", ...mc("/files/list") },
	{ name: "minecraft-players", as: "admin", ...mc("/players") },
	{ name: "minecraft-ports", as: "admin", ...mc("/ports") },
	{ name: "minecraft-player-stats", as: "admin", ...mc("/player-stats") },

	{ name: "guest-users-forbidden", as: "guest", method: "GET", url: "/api/users" },
	{ name: "guest-status", as: "guest", method: "GET", url: "/api/status" },
	{ name: "unknown-server", as: "admin", method: "GET", url: "/api/server/Nope" },
	{ name: "users-empty-body", as: "admin", method: "POST", url: "/api/users", body: {} },
	{ name: "users-create", as: "admin", method: "POST", url: "/api/users", body: { username: "golden-user", password: "GoldenUser!2345", role: "guest" } },
	{ name: "users-after-create", as: "admin", method: "GET", url: "/api/users" },
];

/** The fixture file for the step at `index` (zero-based): NN-name.json. */
export function fixtureFileName(index, name) {
	return `${String(index + 1).padStart(2, "0")}-${name}.json`;
}

// Only the parts of a cookie that are not secret: its name, and its attributes. Expires moves with the clock, so it is a placeholder too.
function reduceSetCookie(value) {
	const [pair, ...attributes] = value.split(";").map((part) => part.trim());
	const name = pair.slice(0, pair.indexOf("="));
	const kept = attributes.map((attr) => {
		const eq = attr.indexOf("=");
		const key = eq < 0 ? attr : attr.slice(0, eq);
		if (key.toLowerCase() === "expires") return "Expires=<TIMESTAMP>";
		return attr;
	});
	return [`${name}=<COOKIE>`, ...kept].join("; ");
}

function pickHeaders(headers) {
	const out = {};
	for (const name of KEPT_HEADERS) {
		const value = headers.get(name);
		if (value === null) continue;
		out[name] = name === "set-cookie" ? reduceSetCookie(value) : value;
	}
	return out;
}

/**
 * Run SCENARIO against a started instance (the result of startInstance). Returns one entry per step, in order.
 * @param {Awaited<ReturnType<typeof import("./instance.js").startInstance>>} panel
 */
export async function record(panel) {
	const ctx = { dir: panel.dir, base: panel.base, port: panel.port };
	const cookies = { admin: undefined, guest: await panel.api.cookieFor(GUEST), anon: "" };
	const results = [];
	for (const step of SCENARIO) {
		// undefined means "the admin session the API client holds"; "" means no cookie at all (Api.call treats "" as a cookie, not as missing).
		const res = await panel.api.call(step.method, step.url, step.body, { cookie: cookies[step.as] });
		const body = normalize(res.json, ctx);
		const request = { as: step.as, method: step.method, url: step.url, ...(step.body !== undefined ? { body: step.body } : {}) };
		results.push({
			name: step.name,
			request,
			response: { status: res.status, headers: pickHeaders(res.headers), body: step.mode === "shape" ? shapeOf(anyMachine(body)) : body },
		});
	}
	return results;
}

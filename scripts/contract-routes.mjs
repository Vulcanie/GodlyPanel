#!/usr/bin/env node
// The HTTP route contract: every route the panel's Express app serves, and every route the community listener serves on its
// own, read from the live Express 4 router stack (not from grep). The Rust server has to match this list.
//
//   node scripts/contract-routes.mjs          write docs/contract/routes.md
//   node scripts/contract-routes.mjs --check  exit 1 if docs/contract/routes.md is not what this would write
//
// The walk fails loudly on anything it can't turn into a plain path (a mount with a parameter, a route whose path is a regular
// expression, an unknown kind of mount), rather than guessing a prefix.
//
// The community listener's "*" route is its page fallback (serve the built UI, or a 503), not an API route, so it is left out;
// so is the panel's, were it ever registered (the panel is built here without its UI).

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
export const DOC_PATH = path.join(ROOT, "docs", "contract", "routes.md");
const UI_FALLBACK = "*";

/**
 * The mount prefix a router layer was registered under, recovered from its regular expression. Express 4 (path-to-regexp 0.1.x)
 * turns "/api/setup" into ^\/api\/setup\/?(?=\/|$), and "/server/:serverName" into ^\/server(?:\/([^/]+?))\/?(?=\/|$) with the
 * parameter names in layer.keys. Anything else throws: a guessed prefix would put routes at the wrong paths.
 */
function mountPrefix(layer, where) {
	const rx = layer.regexp;
	if (!rx) throw new Error(`${where}: a mounted router has no regexp to read its prefix from`);
	if (rx.fast_slash) return "";
	const tail = "\\/?(?=\\/|$)";
	const src = rx.source;
	if (!src.startsWith("^") || !src.endsWith(tail)) throw new Error(`${where}: can't recover the mount prefix from regexp ${src}`);
	const body = src.slice(1, -tail.length);
	const keys = layer.keys || [];
	const PARAM_A = "(?:\\/([^/]+?))";
	const PARAM_B = "(?:\\/([^\\/]+?))";
	let out = "";
	let k = 0;
	for (let i = 0; i < body.length; ) {
		if (body.startsWith("\\/", i)) {
			out += "/";
			i += 2;
		} else if (body.startsWith("\\.", i)) {
			out += ".";
			i += 2;
		} else if (body.startsWith(PARAM_A, i) || body.startsWith(PARAM_B, i)) {
			const key = keys[k++];
			if (!key) throw new Error(`${where}: mount ${src} has a parameter with no name`);
			out += `/:${key.name}`;
			i += body.startsWith(PARAM_A, i) ? PARAM_A.length : PARAM_B.length;
		} else if (/[A-Za-z0-9_~-]/.test(body[i])) {
			out += body[i];
			i += 1;
		} else {
			throw new Error(`${where}: can't recover the mount prefix from regexp ${src}`);
		}
	}
	if (k !== keys.length || !out.startsWith("/")) throw new Error(`${where}: can't recover the mount prefix from regexp ${src}`);
	return out;
}

function joinPath(prefix, sub) {
	if (typeof sub !== "string") throw new Error(`route under ${prefix || "/"} has a non-string path: ${String(sub)}`);
	if (sub === "/") return prefix || "/";
	return prefix + sub;
}

/** Walk one router's stack, collecting every route layer, descending into mounted routers. */
function walk(stack, prefix, out, where) {
	for (const layer of stack) {
		if (layer.route) {
			const route = layer.route;
			const full = joinPath(prefix, route.path);
			if (full === UI_FALLBACK) continue;
			const handlers = route.stack.slice(0, -1).map((l) => l.handle?.name).filter((name) => typeof name === "string" && name.length > 0);
			for (const key of Object.keys(route.methods).filter((k) => route.methods[k])) {
				out.push({ method: key === "_all" ? "ALL" : key.toUpperCase(), path: full, middleware: handlers });
			}
			continue;
		}
		const handle = layer.handle;
		if (handle && Array.isArray(handle.stack)) {
			walk(handle.stack, joinPath(prefix, mountPrefix(layer, where)), out, where);
			continue;
		}
		if (handle && handle._router) {
			throw new Error(`${where}: a whole Express app is mounted (${layer.regexp?.source}); the contract walk doesn't follow sub-apps`);
		}
		// Plain middleware: no route under it.
	}
}

/** Every route on an Express app, sorted by path then method. */
function routesOf(app, where) {
	const stack = app?._router?.stack;
	if (!Array.isArray(stack)) throw new Error(`${where}: the app has no router stack (is it an Express 4 app with routes registered?)`);
	const out = [];
	walk(stack, "", out, where);
	return sortRoutes(out);
}

function sortRoutes(list) {
	return list.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : a.method < b.method ? -1 : a.method > b.method ? 1 : 0));
}

let cached = null;

/**
 * Build the panel app and the community listener app in-process (no port opened, no timers meant to run), and read their routes.
 * @returns {Promise<{ panel: Array<{method: string, path: string, middleware: string[]}>, community: Array<{method: string, path: string, middleware: string[]}> }>}
 */
export async function collectRoutes() {
	if (cached) return cached;
	const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "gp-contract-"));
	// Read once when the server's modules load, so set before importing them (as tests/helpers/inprocess.js does).
	process.env.GHP_DATA_DIR = dataDir;
	process.env.GHP_RESOURCE_ROOT = path.join(ROOT, "resources");
	const { createApp } = await import("../src/server/app.js");
	const app = await createApp({ quiet: true, serveUi: false });
	const { createCommunityApp } = await import("../src/server/services/communityListener.js");
	const community = createCommunityApp({
		hostRule: () => ({ exact: "contract.invalid" }),
		uiDir: path.join(dataDir, "no-ui-here"),
		staffSignIn: () => false,
	});
	cached = {
		panel: routesOf(app, "panel app (src/server/app.js)"),
		community: routesOf(community, "community listener (src/server/services/communityListener.js)"),
	};
	try {
		fs.rmSync(dataDir, { recursive: true, force: true });
	} catch {
		// Windows can hold a file open for a moment; a leftover temp folder is harmless.
	}
	return cached;
}

/** The group a route sits under: the first path segment after /api. */
function groupOf(p) {
	if (!p.startsWith("/api/")) return "(not under /api)";
	return p.split("/")[2] || "(api root)";
}

function table(list) {
	const lines = ["| Method | Path |", "| --- | --- |"];
	for (const r of list) lines.push(`| ${r.method} | ${r.path.replace(/\|/g, "\\|")} |`);
	return lines;
}

function section(title, list) {
	const groups = new Map();
	for (const r of list) {
		const g = groupOf(r.path);
		if (!groups.has(g)) groups.set(g, []);
		groups.get(g).push(r);
	}
	const names = [...groups.keys()].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
	const lines = [`## ${title} (${list.length})`, ""];
	for (const name of names) {
		lines.push(`### ${name} (${groups.get(name).length})`, "");
		lines.push(...table(groups.get(name)), "");
	}
	return lines;
}

/**
 * @param {{ panel: Array<{method: string, path: string}>, community: Array<{method: string, path: string}> }} routes  as collectRoutes() returns them
 * @returns {string} the Markdown for docs/contract/routes.md; deterministic (no dates, no paths on this machine)
 */
export function renderMarkdown(routes) {
	const panel = sortRoutes([...routes.panel]);
	const community = sortRoutes([...routes.community]);
	const total = panel.length + community.length;
	const lines = [
		"# HTTP route contract",
		"",
		"<!-- Generated by scripts/contract-routes.mjs. Do not edit by hand: run `node scripts/contract-routes.mjs`. -->",
		"",
		"The routes the panel's Express app serves, and the ones the community listener serves on its own. The Rust server must match this list.",
		"",
		`Total: ${total} routes (panel ${panel.length}, community listener ${community.length}).`,
		"",
		...section("Panel", panel),
		...section("Community listener", community),
	];
	return lines.join("\n").replace(/\n+$/, "") + "\n";
}

/** Compare the committed doc with what would be written. Line endings are compared as LF, so a checkout with CRLF still matches. */
export async function checkRoutesDoc() {
	const expected = renderMarkdown(await collectRoutes());
	let actual = null;
	try {
		actual = fs.readFileSync(DOC_PATH, "utf8");
	} catch {
		actual = null;
	}
	const same = actual !== null && actual.replace(/\r\n/g, "\n") === expected;
	return { ok: same, expected, actual, file: DOC_PATH };
}

async function main() {
	if (process.argv.includes("--check")) {
		const result = await checkRoutesDoc();
		if (!result.ok) {
			console.error(`docs/contract/routes.md is out of date. Run: node scripts/contract-routes.mjs`);
			process.exit(1);
		}
		console.log("docs/contract/routes.md is up to date.");
		process.exit(0);
	}
	const expected = renderMarkdown(await collectRoutes());
	fs.mkdirSync(path.dirname(DOC_PATH), { recursive: true });
	fs.writeFileSync(DOC_PATH, expected, "utf8");
	const rows = expected.split("\n").filter((l) => /^\| [A-Z]+ \| /.test(l)).length;
	console.log(`Wrote docs/contract/routes.md (${rows} rows).`);
	process.exit(0);
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
	main().catch((err) => {
		console.error(err.stack || err.message);
		process.exit(2);
	});
}

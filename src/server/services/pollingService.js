import { all as allServers, has as hasServer, onChange as onServersChange } from "../data/serverStore.js";
import { broadcastSseEvent } from "./sseHub.js";
import { sendDiscordAlert, discordEnabled } from "./discordService.js";
import { withRcon } from "./rconClient.js";
import { withTimeout } from "../util/async.js";
import { get as getServerEntry } from "../data/serverStore.js";
import { noteServerCameOnline } from "./serverWindows.js";
import { checkPort } from "./portCheck.js";
import { valheimNamesFromLog } from "./valheimPlayers.js";
import { joinAddressFor, sessionFor } from "./serverAddresses.js";
import { checkProcess } from "./processCheck.js";
import { findServerProcesses, ownedProgramRunning, listByNameShared } from "./serverProcesses.js";
import { latestServerStats } from "./serverResourceStats.js";
import { latestStats } from "./systemStats.js";
import { getConfig } from "../config/configStore.js";
import { sanitizeServerStatus } from "../data/sanitize.js";
import { noteServerPlayers } from "./playerTracker.js";
import { roleMention } from "../util/discordRole.js";
import { detectFromScript } from "../util/scriptPorts.js";
import { promises as fsp } from "node:fs";
import { client as engine, rustOwned, refreshMirror } from "./processClient.js";

// The port players connect to. Most entries record it; ARK's don't, so it is read from the start script (re-read only when
// the script changes).
const scriptPortCache = new Map(); // server name -> { mtimeMs, port }
async function connectPortOf(server) {
	if (Number.isInteger(server.port)) return server.port;
	if (!server.startScriptPath) return undefined;
	try {
		const { mtimeMs } = await fsp.stat(server.startScriptPath);
		const cached = scriptPortCache.get(server.name);
		if (cached?.mtimeMs === mtimeMs) return cached.port;
		const port = detectFromScript(await fsp.readFile(server.startScriptPath, "utf8")).port;
		scriptPortCache.set(server.name, { mtimeMs, port });
		return port;
	} catch {
		return undefined;
	}
}

// Holds the latest known status
export let serverStatus = {};

// The static, known-without-asking fields of a server's status: they come from config, not from polling, so withholding them until
// the first poll lands just means the dashboard groups every server under "Unknown" for the first few seconds — longer when a poll
// is slow or hangs, since a hung poll never writes a status entry at all. (With the daemon polling, they are what its status lacks.)
function seedStatus(s, port = s.port) {
	const joinAddress = joinAddressFor(s, port);
	return {
		sessionName: s.sessionName,
		serverPassword: s.serverPassword,
		joinAddress,
		session: sessionFor(s, joinAddress),
		sessionLabel: s.sessionLabel,
		port,
		tags: s.tags ?? [],
		type: s.type,
		// Not yet checked. This used to default to `true`, which meant
		// anything the panel hadn't successfully polled — a server
		// that's simply down, or one whose poll hangs — was reported
		// as up. Claiming a server is running when nothing has
		// confirmed it is the worse failure of the two.
		online: false,
		playerCount: 0,
		playerList: [],
	};
}

/**
 * Bring serverStatus in line with the server list: seed an entry for anything
 * new so it appears on the dashboard immediately rather than only after the
 * next poll reaches it, and drop entries for servers that no longer exist so
 * a deleted server doesn't linger on the dashboard forever.
 *
 * This used to run once at module scope, which stopped working the moment the
 * server list became something loaded asynchronously from disk.
 */
export function syncServerStatusKeys() {
	const names = new Set();
	for (const s of allServers()) {
		names.add(s.name);
		if (!serverStatus[s.name]) serverStatus[s.name] = seedStatus(s);
	}
	for (const name of Object.keys(serverStatus)) {
		if (!names.has(name)) delete serverStatus[name];
	}
}

/** Called once after the server store has loaded. */
export function initPollingState() {
	syncServerStatusKeys();
	onServersChange(syncServerStatusKeys);
}

// Snapshot for diffing
let lastSnapshot = null;

/**
 * The status payload includes each server's join password, so admins and
 * guests get different versions of the same event rather than one payload
 * that would leak credentials to whoever happens to be watching.
 */
function broadcastServerUpdate(serverName, status) {
	broadcastSseEvent(
		{ type: "server_update", serverName, status },
		(client) => client.role === "admin",
		{ kind: "admin" },
	);
	broadcastSseEvent(
		{
			type: "server_update",
			serverName,
			status: sanitizeServerStatus(status, "guest"),
		},
		(client) => client.role !== "admin",
		{ kind: "nonAdmin" },
	);
}

const samePlayers = (a = [], b = []) => a.length === b.length && a.every((p, i) => p === b[i]);

function diffAndBroadcast(current, previous) {
	for (const [serverName, cur] of Object.entries(current)) {
		const prev = previous?.[serverName];

		// No previous reading means this is the first real result for this
		// server — always push it. Skipping it (which is what this used to do
		// for the entire first cycle, and for every newly-added server) left
		// connected clients showing the placeholder state indefinitely, since
		// nothing would ever be detected as a "change" afterwards.
		if (!prev) {
			broadcastServerUpdate(serverName, cur);
			continue;
		}

		// The player *list*, not just the count: one person leaving as another
		// joins keeps the count the same, and that used to go unreported.
		const changed =
			cur.online !== prev.online ||
			cur.playerCount !== prev.playerCount ||
			cur.sessionName !== prev.sessionName ||
			cur.joinAddress !== prev.joinAddress ||
			cur.session !== prev.session ||
			!samePlayers(cur.playerList, prev.playerList);

		if (changed) {
			// A server that came up by itself (a crash-restart, or started by hand)
			// opens a fresh window, which hidden/windowless servers shouldn't keep.
			if (cur.online && !prev.online) noteServerCameOnline(getServerEntry(serverName));
			if (cur.online !== prev.online) {
				console.log(`[poll] ${serverName} is now ${cur.online ? "online" : "offline"}.`);
			}
			broadcastServerUpdate(serverName, cur);
		}
	}
}

// A failing server would otherwise log the same line every cycle, forever —
// twenty of them turn the log into noise and rotate anything useful out. Say
// it when the reason changes, not each time it's true.
const lastProblem = new Map();
function noteProblem(name, message) {
	if (lastProblem.get(name) === message) return;
	lastProblem.set(name, message);
	console.warn(`[poll] ${name}: ${message}`);
}
function clearProblem(name) {
	lastProblem.delete(name);
}

const offline = (base) => ({ ...base, online: false, playerCount: 0, playerList: [] });

// ARK's ListPlayers lines look like "0. Name, 76561198000000000". The id is after the last comma: a player's name can have commas
// in it, and cutting at the first one showed (and tracked) half a name; a line with no comma at all is just the name.
export function parseRconPlayers(text) {
	return text
		.split("\n")
		.map((line) => line.trim())
		.filter((line) => /^\d+\./.test(line))
		.map((line) => {
			const afterNumber = line.slice(line.indexOf(".") + 1).trim();
			const comma = afterNumber.lastIndexOf(",");
			return (comma === -1 ? afterNumber : afterNumber.slice(0, comma)).trim();
		})
		.filter((name) => name !== "");
}

// Games whose console lists players in another way than ARK's "0. Name, id" lines.
const RCON_PLAYERS = {
	// Project Zomboid: "players" answers "Players connected (2):" and then one "-name" line each.
	zomboid: {
		command: "players",
		parse: (text) =>
			text
				.split(/\r?\n/)
				.map((l) => l.trim())
				.filter((l) => l.startsWith("-"))
				.map((l) => l.slice(1).trim()),
	},
	// Rust: "playerlist" answers with JSON, [{ "SteamID": "...", "DisplayName": "..." }, ...].
	rust: {
		command: "playerlist",
		parse: (text) => {
			try {
				const list = JSON.parse(text);
				return Array.isArray(list) ? list.map((p) => p.DisplayName).filter(Boolean) : [];
			} catch {
				return [];
			}
		},
	},
};

// RCON is TCP, so a quick pre-check avoids a slower failed handshake when the
// port's trivially closed. gamedig's protocols are mostly UDP (a TCP pre-check
// wouldn't work at all) and process polling has no port to check, so those
// skip straight to their own method and let it be the sole source of truth.
async function pollRcon(server, base) {
	if (!(await checkPort(server.host, server.rconPort, 1500))) return offline(base);

	const startedAt = Date.now();
	const how = RCON_PLAYERS[server.type];
	const text = await withRcon(server, (_rcon, send) => send(how?.command ?? "ListPlayers"), { timeoutMs: 5000 });
	const ping = Date.now() - startedAt;
	const players = (how?.parse ?? parseRconPlayers)(text);
	return { ...base, online: true, playerCount: players.length, playerList: players, ping };
}

/**
 * The names in a query's player list. A game may report a player with no name (Valheim does: it says how many are on, with every
 * name blank), and the entry is then an object; only real names are kept, never the object itself.
 */
export function playerNames(players) {
	return (players ?? []).map((p) => (typeof p === "string" ? p : p?.name)).filter((n) => typeof n === "string" && n.trim() !== "");
}

// Loaded on first use: a setup with no gamedig-polled servers never pays for
// the library's hundred-odd protocol modules at startup.
let gamedig = null;
async function pollGamedig(server, base) {
	gamedig ??= (await import("gamedig")).GameDig;
	const protocol = server.queryProtocol || server.type;
	const state = await withTimeout(
		gamedig.query({
			type: protocol,
			host: server.host,
			port: server.queryPort || server.port,
			socketTimeout: 4000,
			...(protocol === "palworld" ? { username: "admin", password: server.rconPassword } : {}),
		}),
		6000,
		"gamedig query",
	);
	const count = state.players.length;
	let names = playerNames(state.players);
	// Valheim counts its players but doesn't name them in the query: its log does.
	if (server.type === "valheim" && count > 0 && names.length < count) names = await valheimNamesFromLog(server, { max: count });
	return {
		...base,
		online: true,
		sessionName: base.sessionName || state.name,
		playerCount: count,
		maxplayers: state.maxplayers,
		playerList: names,
		ping: state.ping,
	};
}

// No port to check — process running means the server is up. These games
// don't expose a queryable port, which is why they use process detection.
async function pollProcess(server, base) {
	let running = await checkProcess(server.processName);
	// Another server running the same program isn't this one: look at where it runs from.
	// If that lookup fails, the program was found by name a moment ago, so it stays up rather than flickering to offline.
	// (From one listing shared by every server in this cycle, not a PowerShell per server.)
	if (running) running = ownedProgramRunning(await findServerProcesses(server, { list: listByNameShared }));
	return { ...base, online: running, playerCount: 0, playerList: [] };
}

const POLLERS = { rcon: pollRcon, gamedig: pollGamedig, process: pollProcess };

async function pollOne(server) {
	const name = server.name;
	const port = await connectPortOf(server);
	const base = {
		sessionName: server.sessionName,
		serverPassword: server.serverPassword,
		joinAddress: joinAddressFor(server, port),
		session: sessionFor(server, joinAddressFor(server, port)),
		sessionLabel: server.sessionLabel,
		port,
		tags: server.tags ?? [],
		type: server.type,
	};

	let status;
	try {
		const poll = POLLERS[server.method];
		status = poll
			? await withTimeout(poll(server, base), 8000, "poll")
			: offline(base);
		clearProblem(name);
	} catch (error) {
		noteProblem(name, error.message);
		status = offline(base);
	}

	// The server may have been deleted while this poll was in flight; writing
	// it back would resurrect a ghost entry on the dashboard.
	if (hasServer(name)) serverStatus[name] = status;
}

/**
 * Poll one server now and return its fresh status. For code that has just
 * stopped or started something and needs the real answer rather than whatever the
 * last scheduled cycle saw.
 */
export async function pollServerNow(name) {
	const server = getServerEntry(name);
	if (!server) return null;
	if (rustOwned()) {
		const status = await engine.poll(name);
		await mergeRustStatus(server, status);
		return serverStatus[name] ?? null;
	}
	await pollOne(server);
	return serverStatus[name] ?? null;
}

// Renders a percentage as a fixed-width block bar (Discord has no real
// progress-bar element, so this is the text approximation of the
// dashboard's RAM/CPU meters — mirrors SystemStatsBar.jsx on the frontend).
function textBar(percent, length = 10) {
	const filled = Math.round((Math.min(Math.max(percent, 0), 100) / 100) * length);
	return "█".repeat(filled) + "░".repeat(length - filled);
}

export function buildServerDashboard(status) {
	const adminRoleId = getConfig().discord.adminRoleId;

	let msg = `**Server Status Dashboard**\n\n`;

	if (latestStats) {
		const usedGB = (latestStats.usedMemMB / 1024).toFixed(1);
		const totalGB = (latestStats.totalMemMB / 1024).toFixed(1);
		msg += `🖥️ **System**\n`;
		msg += `RAM \`${textBar(latestStats.usedMemPercent)}\` ${latestStats.usedMemPercent}% (${usedGB}/${totalGB} GB)\n`;
		msg += `CPU \`${textBar(latestStats.cpuPercent)}\` ${latestStats.cpuPercent}%\n\n`;
	}

	const statsByName = Object.fromEntries(
		latestServerStats.map((s) => [s.name, s]),
	);

	const entries = Object.entries(status);
	const onlineEntries = entries.filter(([, s]) => s.online);
	const offlineNames = entries.filter(([, s]) => !s.online).map(([name]) => name);

	for (const name of offlineNames) {
		msg += `🔴 **${name}** — offline\n`;
	}
	for (const [name, s] of onlineEntries) {
		msg += `🟢 **${name}**\n`;
		// The session name is the game's own name for the server; the address is the public address and game port (Settings -> Network).
		msg += `• Session: \`${s.session || s.sessionName || "N/A"}\`\n`;
		// The address on its own line only when the session was set to something else.
		if (s.joinAddress && s.session && s.session !== s.joinAddress) msg += `• Address: \`${s.joinAddress}\`\n`;
		msg += `• Password: \`${s.serverPassword || "None"}\`\n`;

		const stat = statsByName[name];
		if (stat && stat.running) {
			const ramGB = (stat.ramMB / 1024).toFixed(1);
			msg += `• CPU/RAM: \`${stat.cpuPercent}%\` / \`${ramGB} GB\`\n`;

			if (s.type === "minecraft" && stat.heapMaxMB) {
				const heapUsedGB = (stat.heapUsedMB / 1024).toFixed(1);
				const heapMaxGB = (stat.heapMaxMB / 1024).toFixed(1);
				msg += `• Heap \`${textBar(stat.heapPercent)}\` ${stat.heapPercent}% (${heapUsedGB}/${heapMaxGB} GB)\n`;
			}
		}
	}

	msg += "\n_Last updated: " + new Date().toLocaleTimeString() + "_";
	// The role mention is optional now that Discord is opt-in, so don't leave
	// a dangling blank line when it isn't set.
	if (adminRoleId) msg += `\n${roleMention(adminRoleId)}`;
	return msg.trim();
}

// The daemon's status, put over the seed of what only this process knows (the join address, the password, the tags).
async function mergeRustStatus(server, rust) {
	if (!hasServer(server.name)) return;
	const port = (await connectPortOf(server)) ?? rust?.port;
	const seed = seedStatus(server, port);
	// The daemon's own bookkeeping (when it looked, why a look failed) is not part of the status the panel has always served.
	const { lastChecked: _when, error: _why, ...fields } = rust ?? {};
	const known = Object.fromEntries(Object.entries(fields).filter(([, v]) => v !== null && v !== undefined));
	serverStatus[server.name] = { ...seed, ...known, sessionName: seed.sessionName || known.sessionName, port };
}

let lastDashboardAt = 0;

// What follows a round of polling, whoever did the polling.
function afterPoll(dashboardDue = true) {
	for (const [name, status] of Object.entries(serverStatus)) noteServerPlayers(name, status);

	diffAndBroadcast(serverStatus, lastSnapshot);
	lastSnapshot = structuredClone(serverStatus);

	// Not awaited: a slow or hung Discord request must never hold up the
	// next poll — the overlap guard above would just skip cycles until it
	// gave up. Skipped entirely when Discord is off, rather than building
	// a message nobody will read.
	if (dashboardDue && discordEnabled()) {
		sendDiscordAlert(buildServerDashboard(serverStatus)).catch(() => {});
	}
}

/**
 * With the daemon polling: take its latest statuses and do what a polling round used to do with them. The dashboard message goes out
 * only when the daemon has checked something since the last one, as before (one message per round, not per look).
 */
async function refreshFromRust() {
	const snap = await refreshMirror();
	if (!snap) return;
	let newest = 0;
	for (const server of allServers()) {
		const rust = snap.statuses?.[server.name];
		if (!rust) continue;
		await mergeRustStatus(server, rust);
		newest = Math.max(newest, Number(rust.lastChecked) || 0);
	}
	const due = newest > lastDashboardAt;
	if (due) lastDashboardAt = newest;
	afterPoll(due);
}

// Guards against an overlapping cycle if one run is still in flight when the
// next tick fires (each server has up to an 8s budget, so a slow cycle could
// otherwise stack on top of the next one and compound things like ARK's
// single-RCON-session contention).
let isPolling = false;

// Main polling function
export const pollServers = async () => {
	if (rustOwned()) {
		// The daemon does the polling; this takes its answer. (Callers that ask for a poll want fresh data: a look at its snapshot is that.)
		if (isPolling) return;
		isPolling = true;
		try {
			await refreshFromRust();
		} catch (err) {
			console.error("pollServers (daemon) error:", err);
		} finally {
			isPolling = false;
		}
		return;
	}
	if (isPolling) {
		console.warn("[poll] Previous cycle still running — skipping this tick.");
		return;
	}
	isPolling = true;

	try {
		await Promise.allSettled(allServers().map(pollOne));
		afterPoll();
	} catch (err) {
		console.error("pollServers fatal error:", err);
	} finally {
		isPolling = false;
	}
};

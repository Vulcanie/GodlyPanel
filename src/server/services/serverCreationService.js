import { spawn } from "child_process";
import { platform } from "../platform/index.js";
import crypto from "node:crypto";
import { promises as fs } from "fs";
import path from "path";
import { all as allServers, add as addServer } from "../data/serverStore.js";
import { GAME_TEMPLATES, getTemplate } from "../data/gameTemplates.js";
import { startServer, stopServer } from "./serverControl.js";
import { pollServers } from "./pollingService.js";
import { paths } from "../paths.js";
import { getConfig } from "../config/configStore.js";
import { panelPort as livePanelPort } from "../util/panelPort.js";
import { getSecrets } from "../config/secretsStore.js";
import { ensureSteamCmd, isSteamCmdInstalled } from "./steamCmdProvisioner.js";
import { installZipRelease, resolveRelease, describeSize } from "./zipInstall.js";
import { installWebDownload, resolveWebDownload, describeWebSize, describeWebExtras } from "./webInstall.js";
import { assertStorageHeadroom } from "./storageService.js";
import { inspectFolder } from "./folderCheck.js";
import { resolveResource } from "../../shared/resources.js";
import { deriveLaunch } from "./batchLaunch.js";
import { applyInstallSteps, getPack, listingFromPack, planPack } from "../games/packRuntime.js";
import { supportsOs } from "../games/packs.js";
import { writeMarker } from "./serverRemoval.js";
import { implicitPortsOf, usageOf, firstSafePort, blockLayout, firstFreeRun } from "../data/portRules.js";
import { portBusy } from "../util/portProbe.js";
import { steamBranchArgs, steamModArgs } from "../util/steamBranch.js";
import {
	trackSteamCmd,
	untrackSteamCmd,
	markJobActive,
	markJobDone,
} from "./processRegistry.js";

// Job tracking — creation jobs are long-running (SteamCMD installs can take
// many minutes) so the API returns a jobId immediately and the frontend
// polls for progress, same pattern as the update-logs flow. Kept in memory
// for speed, but also persisted to disk: a successful job ends by
// restarting the API itself (see runJob), which wipes the in-memory Map —
// without the disk copy, a poll landing just after that restart would see
// "Unknown job" instead of the "done" status it just missed.
const jobs = new Map();
const JOBS_DIR = paths.creationLogsDir;

async function saveJobState(jobId, job) {
	try {
		await fs.mkdir(JOBS_DIR, { recursive: true });
		await fs.writeFile(
			path.join(JOBS_DIR, `${jobId}.json`),
			JSON.stringify(job),
			"utf8",
		);
	} catch {
		// Best-effort — the in-memory copy is still authoritative for as
		// long as this process is alive.
	}
}

function setStatus(jobId, patch) {
	const job = jobs.get(jobId);
	if (!job) return;
	Object.assign(job, patch);
	saveJobState(jobId, job);
}

/**
 * What the create form is told about each game. A game with a pack (games/<id>.toml with a [ui] table) is listed from the pack;
 * the rest from their JS definitions. `fromPacks: false` lists every game from the JS definitions (the parity test compares the two).
 */
export function listTemplates({ fromPacks = true } = {}) {
	return GAME_TEMPLATES.filter((t) => {
		const pack = getPack(t.id);
		return !pack || supportsOs(pack, platform.id);
	}).map((t) => (fromPacks && listingFromPack(getPack(t.id))) || listingFromTemplate(t));
}

function listingFromTemplate(t) {
	// Strip the generator functions — only the frontend-relevant metadata.
	return ({
		id: t.id,
		displayName: t.displayName,
		type: t.type,
		sharedInstall: Boolean(t.sharedInstall),
		fields: t.fields,
		ports: t.ports,
		implicitPorts: t.ports.some((p) => p.key === "port") ? implicitPortsOf(t) : [],
		mapChoices: t.mapChoices ?? null,
		fieldMeta: t.fieldMeta ?? null,
		requiresEula: Boolean(t.requiresEula),
		sessionIsAddress: Boolean(t.sessionIsAddress),
		// Where a game that is not installed through SteamCMD comes from, for the dialog that asks before anything is downloaded.
		zipInstall: t.zipInstall ? { repo: t.zipInstall.repo, asset: t.zipInstall.asset } : null,
		// The same for a game downloaded from its maker's website (Minecraft, Terraria): what it is called and the hosts it may come from.
		webInstall: t.webInstall ? { label: t.webInstall.label, hosts: t.webInstall.hosts } : null,
	});
}

// What createServer hands out: the server's slug and a time. Anything else asked for (it arrives in the address of the request)
// is not a job of ours and must not become part of a file path.
const JOB_ID = /^[a-z0-9-]+-\d+$/;

export async function getJob(jobId) {
	if (!JOB_ID.test(String(jobId))) return null;
	const inMemory = jobs.get(jobId);
	if (inMemory) return inMemory;
	try {
		const raw = await fs.readFile(path.join(JOBS_DIR, `${jobId}.json`), "utf8");
		return JSON.parse(raw);
	} catch {
		return null;
	}
}

export function slugify(name) {
	return name
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, "-")
		.replace(/(^-|-$)/g, "")
		.slice(0, 40);
}

/**
 * The template a stored server came from. Two templates can share a `type`
 * (both ARK games), so the game's app id settles which.
 */
export function templateOfServer(server) {
	const sameType = GAME_TEMPLATES.filter((t) => t.type === server.type);
	return sameType.find((t) => t.updateAppId && t.updateAppId === String(server.updateAppId)) ?? sameType[0] ?? null;
}

/** The ports a game takes for itself, given the game port chosen for it. */
export function impliedPortsFor(template, ports) {
	if (!ports?.port) return [];
	return implicitPortsOf(template).map(({ offset, label, precaution }) => ({ port: ports.port + offset, offset, label, precaution }));
}

// Every -Port=/-QueryPort=/-RCONPort= in a start script. ARK: Survival Evolved
// Every game port also keeps the port after it free (see portRules.js).
const SCRIPT_PORT_NAMES = { port: "game port", queryport: "query port", rconport: "RCON port" };
function addScriptPorts(add, content, owner) {
	for (const m of content.matchAll(/-(Port|QueryPort|RCONPort)=(\d+)/gi)) {
		add(Number(m[2]), owner, SCRIPT_PORT_NAMES[m[1].toLowerCase()]);
		if (m[1].toLowerCase() === "port") add(Number(m[2]) + 1, owner, "kept free next to its game port");
	}
}

const ENTRY_PORT_NAMES = { port: "game port", queryPort: "query port", rconPort: "RCON port" };

/** "\"Valheim\" (game port)" / "\"A\" (game port) and \"B\" (query port)": who holds a port, and as what. */
export function describeOwners(list) {
	const byServer = new Map();
	for (const { server, what } of list ?? []) byServer.set(server, [...(byServer.get(server) ?? []), what]);
	return [...byServer].map(([server, uses]) => `"${server}" (${uses.join(", ")})`).join(" and ") || "another server";
}

/**
 * Who has each port: a map from port number to [{ server, what }], where `what` says how that server uses it. Everything that
 * counts as taken is in it: the ports written in a server's entry, the ones its game takes for itself next to the game port, and
 * (for ARK, whose entries don't record them) the ones in its start script. `excludeName` leaves one server's own out, for
 * checking a change to them.
 */
export async function portOwners(extraScanDir, { excludeName, excludeScript } = {}) {
	const owners = new Map();
	const add = (port, server, what) => {
		const list = owners.get(port) ?? [];
		if (!list.some((o) => o.server === server && o.what === what)) list.push({ server, what });
		owners.set(port, list);
	};
	for (const s of allServers()) {
		if (s.name === excludeName) continue;
		for (const key of ["port", "queryPort", "rconPort"]) {
			if (s[key]) add(s[key], s.name, ENTRY_PORT_NAMES[key]);
		}
		// A server's implied ports are as taken as the ones written in its entry.
		for (const { port, label, precaution } of impliedPortsFor(templateOfServer(s), s)) {
			add(port, s.name, precaution ? "kept free next to its game port" : label);
		}
		// ARK entries don't record their game or query port, only the start script
		// does; read it so a sibling's ports (and its raw socket) are counted too.
		if (s.type === "ark" && s.startScriptPath && s.startScriptPath !== excludeScript) {
			try {
				addScriptPorts(add, await fs.readFile(s.startScriptPath, "utf8"), s.name);
			} catch {
				// No script to read.
			}
		}
	}

	// ARK's shared-install maps don't store their actual game/query port in
	// servers.js at all (only rconPort is tracked there — those two are
	// baked directly into each map's Start_<Map>.bat) — so for a shared
	// install, scan the existing start scripts for -Port=/-QueryPort=
	// values too, or a fresh ARK map would happily suggest a port one of
	// its siblings is already using.
	if (extraScanDir) {
		try {
			const files = await fs.readdir(extraScanDir);
			for (const file of files) {
				if (!/^Start_.*\.bat$/i.test(file)) continue;
				if (excludeScript && platform.path.join(extraScanDir, file).toLowerCase() === String(excludeScript).toLowerCase()) continue;
				const full = platform.path.join(extraScanDir, file);
				const content = await fs.readFile(full, "utf8");
				const owner = allServers().find((x) => String(x.startScriptPath).toLowerCase() === full.toLowerCase())?.name ?? file;
				addScriptPorts(add, content, owner);
			}
		} catch {
			// Directory doesn't exist yet (no shared install) — nothing to scan.
		}
	}

	return owners;
}

// Every port taken, as a set. `exclude` leaves one server's own ports out, for checking a change to them.
export async function usedPorts(extraScanDir, options = {}) {
	return new Set((await portOwners(extraScanDir, options)).keys());
}

// Where a new server's ports go: its game ports (game, what the game keeps beside it, query) as one run of consecutive ports
// counted up from Settings' game start, and its RCON/telnet ports one at a time from the RCON start. Each pool moves by its own
// step, which can be negative. Skipped: ports other servers hold, reserved ports, and any port something on this PC is holding
// right now (a server the panel doesn't manage, or another program).
async function suggestPorts(template, extraScanDir) {
	const { portAllocation } = getConfig();
	const taken = new Set([...(await usedPorts(extraScanDir)), ...portAllocation.reservedPorts]);
	const isTaken = async (port) => taken.has(port) || (await portBusy(port));
	const claim = async (pool, start, step, width) => {
		const base = await firstFreeRun({ start, step, width, isTaken });
		if (base === null) throw new Error(`There is no free ${pool} port left going from ${start} by ${step}. Change the starting port or step in Settings.`);
		for (let port = base; port < base + width; port++) taken.add(port);
		return base;
	};

	const game = {};
	if (template.ports.some((p) => p.key === "port")) {
		const { queryOffset, size } = blockLayout(template);
		game.port = await claim("game", portAllocation.gameStart, portAllocation.gameStep, size);
		if (queryOffset !== null) game.queryPort = game.port + queryOffset;
	}

	const ports = {};
	for (const p of template.ports) {
		ports[p.key] = game[p.key] ?? (await claim("RCON", portAllocation.rconStart, portAllocation.rconStep, 1));
	}
	return ports;
}

/**
 * A per-server RCON password by default, rather than the shared "adminpass"
 * the original used. That password is effectively a remote console key, and
 * reusing one across every server on a machine that's about to be reachable
 * from the LAN is not a good default.
 */
function suggestRconPassword() {
	const { servers } = getConfig();
	if (servers.defaultRconPasswordMode === "fixed") {
		return getSecrets().fixedRconPassword || crypto.randomBytes(12).toString("base64url");
	}
	return crypto.randomBytes(12).toString("base64url");
}

export async function suggestParams(templateId) {
	const template = getTemplate(templateId);
	if (!template) throw new Error(`Unknown template: ${templateId}`);

	let sharedInstallDir = null;
	if (template.sharedInstall) {
		const sibling = allServers().find(
			(s) => s.type === template.type && s.updateAppId === template.updateAppId,
		);
		sharedInstallDir = sibling?.installDir?.replace(/[\\/]$/, "") ?? null;
	}

	return {
		ports: await suggestPorts(template, sharedInstallDir),
		sharedInstallDir,
		rconPassword: suggestRconPassword(),
		// What the session field is filled in from, for the games where it is the address players join by.
		publicAddress: getConfig().network.publicAddress,
		// Shown as the form's default so it's clear where this will go.
		defaultInstallParent: inspectFolder(getConfig().paths.serversRoot).resolved,
	};
}

export async function validateNewServer(template, name, ports, sharedInstallDir) {
	if (!name || !name.trim()) throw new Error("A server name is required.");
	// Servers are looked up by name in plain objects all over the panel (live status, options, intent), where "__proto__" would
	// replace the object's prototype instead of adding an entry, and "constructor" would find a function that is already there.
	if (name.trim() in Object.prototype) throw new Error(`"${name.trim()}" can't be used as a server name. Choose another.`);
	if (allServers().some((s) => s.name === name)) {
		throw new Error(`A server named "${name}" already exists.`);
	}
	const labelOf = (key) => template.ports.find((p) => p.key === key)?.label ?? key;
	const entries = Object.entries(ports);

	// Whole numbers in the range a game can use (below 1024 needs special rights and clashes with system services), and not the
	// panel's own port or one reserved in Settings: the same rules as changing the ports of a server that exists (serverPorts.js).
	const panelPort = livePanelPort();
	const reserved = new Set(getConfig().portAllocation.reservedPorts);
	for (const [key, value] of entries) {
		if (!Number.isInteger(value) || value < 1024 || value > 65535) throw new Error(`${labelOf(key)} must be a whole number from 1024 to 65535.`);
		if (value === panelPort) throw new Error(`${value} is the port GodlyPanel itself uses, so ${labelOf(key).toLowerCase()} can't be ${value}.`);
		if (reserved.has(value)) throw new Error(`${value} is on the reserved list in Settings, so ${labelOf(key).toLowerCase()} can't use it.`);
	}

	// Two of this server's own ports can't be the same.
	const seen = new Map();
	for (const [key, value] of entries) {
		if (seen.has(value)) {
			throw new Error(`${labelOf(seen.get(value))} and ${labelOf(key)} are both ${value}. Each needs its own port.`);
		}
		seen.set(value, key);
	}

	const owners = await portOwners(sharedInstallDir);
	const used = new Set(owners.keys());

	// Ports the game takes for itself next to the game port. Choosing one of them
	// for something else is what makes a server that starts but can't be reached.
	const implied = impliedPortsFor(template, ports);
	for (const item of implied) {
		const { port, offset, label } = item;
		if (port > 65535) throw new Error(`${template.displayName} also needs port ${port} (game port + ${offset}, for ${label}), which doesn't exist. Choose a lower game port.`);
		const clash = entries.find(([key, value]) => key !== "port" && value === port);
		if (clash) {
			throw new Error(
				`${labelOf(clash[0])} ${port} is the game port + ${offset}, which ${usageOf(template.displayName, item)}. ` +
					`Pick a different ${labelOf(clash[0]).toLowerCase()} — ${firstSafePort(ports.port, implied)} or higher is safe.`,
			);
		}
		if (used.has(port)) {
			throw new Error(
				item.precaution
					? `${template.displayName} keeps port ${port} free next to the game port (game port + ${offset}), and ${describeOwners(owners.get(port))} is already using it. Choose a different game port.`
					: `${template.displayName} also needs port ${port} (game port + ${offset}, for ${label}), and ${describeOwners(owners.get(port))} is already using it. Choose a different game port.`,
			);
		}
	}

	for (const [key, value] of entries) {
		if (used.has(value)) {
			throw new Error(`Port ${value} (${labelOf(key)}) is already used by ${describeOwners(owners.get(value))}.`);
		}
	}
}

async function runSteamCmd(installDir, appId, logStream, branch, mod) {
	// Resolves the configured path, or downloads SteamCMD from Valve the first
	// time it's needed — a fresh install has none, and making the user go and
	// find it is a poor first experience.
	const steamCmdPath = await ensureSteamCmd((msg) => logStream.write(`${msg}\n`));

	return new Promise((resolve, reject) => {
		const args = [
			"+force_install_dir",
			installDir,
			"+login",
			"anonymous",
			...steamModArgs(appId, mod),
			"+app_update",
			String(appId),
			...steamBranchArgs(branch),
			"validate",
			"+quit",
		];
		const child = spawn(steamCmdPath, args, {
			windowsHide: true,
			stdio: ["ignore", logStream, logStream],
		});
		trackSteamCmd(child.pid);
		child.on("error", (err) => {
			untrackSteamCmd(child.pid);
			reject(err);
		});
		child.on("exit", (code) => {
			untrackSteamCmd(child.pid);
			// SteamCMD's own exit-code quirk (self-update relaunch reporting
			// non-zero even after a real success) is already documented
			// elsewhere in this codebase — treat any exit as "done" and let
			// the caller verify the install actually produced files, rather
			// than trusting the code alone.
			resolve(code);
		});
	});
}

/** The end of a file, as text — enough to read SteamCMD's verdict. */
async function tailOfFile(file, bytes = 64 * 1024) {
	const handle = await fs.open(file, "r");
	try {
		const { size } = await handle.stat();
		const length = Math.min(bytes, size);
		const buf = Buffer.alloc(length);
		await handle.read(buf, 0, length, size - length);
		return buf.toString("utf8");
	} finally {
		await handle.close();
	}
}

/**
 * Install a game with SteamCMD and only return once SteamCMD itself says it
 * worked.
 *
 * The exit code can't be used (a self-update relaunch reports non-zero after a
 * real success), and neither can "did some files appear": a failed install
 * still leaves an empty steamapps folder behind, which is how a Conan server
 * with no game in it once got registered as successfully created. SteamCMD's
 * own closing line is the reliable signal.
 *
 * A freshly downloaded SteamCMD very often fails its first real install with
 * "Missing configuration" and succeeds on the next run, so that one failure is
 * retried. Anything else (disk full, no such app) fails straight away with
 * SteamCMD's actual error rather than looping.
 */
async function installWithRetries(installDir, appId, logStream, logPath, log, maxAttempts = 3, branch = "", mod = "") {
	const success = new RegExp(`Success! App '${appId}' (fully installed|already up to date)`, "i");

	for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
		const code = await runSteamCmd(installDir, appId, logStream, branch, mod);
		log(`SteamCMD exited with code ${code}.`);

		// Let the log stream flush what SteamCMD wrote before reading it back.
		await new Promise((resolve) => setImmediate(resolve));
		const tail = await tailOfFile(logPath).catch(() => "");
		if (success.test(tail)) return;

		const errorLine = [...tail.matchAll(/^ERROR!.*$/gim)].map((m) => m[0].trim()).pop();
		if (/Missing configuration/i.test(tail) && attempt < maxAttempts) {
			log("SteamCMD needs a second run after its first-time setup — trying again.");
			continue;
		}
		throw new Error(
			errorLine
				? `SteamCMD couldn't install the game: ${errorLine.replace(/^ERROR!\s*/i, "")}`
				: "SteamCMD finished without confirming the install — check the log for the real error.",
		);
	}
}

async function writeFileEnsuringDir(fullPath, content) {
	await fs.mkdir(path.dirname(fullPath), { recursive: true });
	await fs.writeFile(fullPath, content, "utf8");
}

async function runJob(jobId, template, params, deps = {}) {
	const logDir = paths.creationLogsDir;
	await fs.mkdir(logDir, { recursive: true });
	const logPath = path.join(logDir, `${jobId}.log`);
	const logFd = await fs.open(logPath, "a");
	const logStream = logFd.createWriteStream();
	setStatus(jobId, { logPath });
	markJobActive(jobId, { kind: "create", label: `Creating ${params.name}`, serverName: params.name });

	const log = (msg) => logStream.write(`${msg}\n`);

	try {
		let installDir = params.installDir;
		let skipInstall = false;

		if (template.sharedInstall && params.sharedInstallDir) {
			installDir = params.sharedInstallDir;
			skipInstall = true;
			log(`Reusing existing shared install at ${installDir} — no reinstall needed.`);
		}

		await fs.mkdir(installDir, { recursive: true });

		// Templates with no updateAppId (e.g. the Minecraft modpack template)
		// have no Steam install at all — everything is written directly.
		if (!skipInstall && template.zipInstall) {
			// A game installed from a GitHub release zip (zipInstall, see gameTemplates.js) instead of through SteamCMD.
			log(`Installing ${template.displayName} from GitHub to ${installDir} ...`);
			await installZipRelease(template.zipInstall, installDir, {
				log,
				onStage: (status) => setStatus(jobId, { status }),
				...(deps.zip ?? {}),
			});
		} else if (!skipInstall && template.webInstall) {
			// A game downloaded from its maker's website (webInstall, see gameTemplates.js).
			log(`Installing ${template.displayName} from its maker's website to ${installDir} ...`);
			await installWebDownload(template.webInstall, installDir, {
				log,
				onStage: (status) => setStatus(jobId, { status }),
				...(deps.web ?? {}),
			});
		} else if (!skipInstall && template.updateAppId) {
			setStatus(jobId, { status: "installing" });
			log(`Installing appid ${template.updateAppId} to ${installDir} ...`);
			await installWithRetries(installDir, template.updateAppId, logStream, logPath, log, 3, template.updateBranch, template.updateMod);
		}

		setStatus(jobId, { status: "configuring" });
		const p = {
			...params,
			installDir,
			steamCmdRoot: getConfig().paths.serversRoot,
			// The copy the install above actually used. Entries used to record
			// <installDir>steamcmd.exe, which nothing ever put there, so the first
			// panel-driven update of a new server failed with a missing file.
			steamCmdExe: getConfig().paths.steamCmdPath,
			slug: params.slug,
			// Template builder functions (buildStartScript, buildServerEntry,
			// etc.) only ever see this params object, never the template
			// itself — installLayoutRoot has to be copied over explicitly or
			// every ${p.installLayoutRoot} in them silently renders as the
			// literal string "undefined" (exactly what happened here).
			installLayoutRoot: template.installLayoutRoot,
			startScriptFilename: template.buildStartScriptFilename
				? template.buildStartScriptFilename(params)
				: null,
		};

		const scriptRelDir =
			template.installLayoutRoot && !template.scriptAtRoot
				? platform.path.join(installDir, template.installLayoutRoot)
				: installDir;

		if (template.buildStartScript) {
			const scriptFullPath = platform.path.join(scriptRelDir, p.startScriptFilename);
			log(`Writing start script: ${scriptFullPath}`);
			await writeFileEnsuringDir(scriptFullPath, template.buildStartScript(p));
		}

		if (template.buildInnerStartScript) {
			const innerPath = platform.path.join(scriptRelDir, "Start_Server.bat");
			log(`Writing inner start script: ${innerPath}`);
			await writeFileEnsuringDir(innerPath, template.buildInnerStartScript(p));
		}

		if (template.buildConfigFile) {
			// Config files live wherever the game actually reads them from —
			// under installLayoutRoot when set — regardless of scriptAtRoot
			// (Enshrouded's launcher sits at the install root, but its config
			// is still nested under installLayoutRoot).
			const configBaseDir = template.installLayoutRoot
				? platform.path.join(installDir, template.installLayoutRoot)
				: installDir;
			const { relPath, content } = template.buildConfigFile(p);
			const configFullPath = platform.path.join(configBaseDir, relPath);
			log(`Writing config file: ${configFullPath}`);
			await writeFileEnsuringDir(configFullPath, content);
		}

		const installWarnings = [];
		if (template.patchInstalledConfig) {
			// A setting the game keeps in a file its install ships with (Subsistence's ports), changed in place.
			// Relative to the install folder itself, which is where those files are.
			const target = platform.path.join(installDir, template.patchInstalledConfig.relPath);
			const original = await fs.readFile(target, "utf8").catch(() => null);
			if (original !== null) {
				const patched = template.patchInstalledConfig.apply(original, p);
				if (patched !== original) await fs.writeFile(target, patched, "utf8");
				log(`Set the server's ports in: ${target}`);
			} else if (template.patchInstalledConfig.create) {
				// Not there yet: the game writes it the first time it runs, so make one with just these settings.
				await writeFileEnsuringDir(target, template.patchInstalledConfig.create(p));
				log(`Created ${target} with the server's ports (the game fills in the rest the first time it runs).`);
			} else {
				log(`(${target} wasn't found, so the game keeps its own default ports. Set them in that file by hand.)`);
				installWarnings.push(`${platform.path.basename(target)} wasn't found after the install, so the game will use its own default ports instead of the ones you chose. Set them in that file.`);
			}
		}

		if (template.rconConfigRelPath) {
			// Enable RCON in the freshly-installed config, matching the fix
			// already applied to the hand-set-up Conan server — a fresh
			// install ships with it off by default. Same installLayoutRoot
			// caveat as buildConfigFile above.
			const rconBaseDir = template.installLayoutRoot
				? platform.path.join(installDir, template.installLayoutRoot)
				: installDir;
			const rconPath = platform.path.join(rconBaseDir, template.rconConfigRelPath);
			log(`Enabling RCON in: ${rconPath}`);
			let content = await fs.readFile(rconPath, "utf8").catch(() => null);
			if (content !== null) {
				content = content
					.replace(/RconEnabled=\d/, "RconEnabled=1")
					.replace(/RconPassword=\S*/, `RconPassword=${p.rconPassword}`)
					.replace(/RconPort=\d+/, `RconPort=${p.rconPort}`);
				await fs.writeFile(rconPath, content, "utf8");
			} else {
				log(`(RCON config not found yet at ${rconPath} — skipping, enable manually if needed.)`);
			}
		}

		for (const file of template.copyInstalledFiles ?? []) {
			// A file the game ships inside its own install, copied to where it is read from and edited. Never over one already there.
			const from = platform.path.join(installDir, file.from);
			const to = platform.path.join(installDir, file.to);
			const exists = await fs.access(to).then(() => true, () => false);
			if (exists) continue;
			try {
				await fs.mkdir(path.dirname(to), { recursive: true });
				await fs.copyFile(from, to);
				log(`Copied the game's own ${platform.path.basename(from)} to ${to}`);
			} catch (e) {
				log(`(Couldn't copy ${from}: ${e.message}. The game uses its built-in copy.)`);
			}
		}

		if (template.copyStaticAssets) {
			const templatesRoot = resolveResource("templates");
			for (const asset of template.copyStaticAssets) {
				const src = platform.path.join(templatesRoot, asset.from);
				const dest = platform.path.join(installDir, asset.to);
				log(`Copying static asset: ${asset.from} -> ${dest}`);
				await fs.mkdir(path.dirname(dest), { recursive: true });
				await fs.copyFile(src, dest);
			}
		}

		if (template.buildExtraFiles) {
			for (const { relPath, content } of template.buildExtraFiles(p)) {
				const fullPath = platform.path.join(installDir, relPath);
				log(`Writing file: ${fullPath}`);
				await writeFileEnsuringDir(fullPath, content);
			}
		}

		// Heavier, template-specific async work (mod resolution/downloads,
		// overrides copy, etc.) — runs before the server is registered so a
		// still-downloading server never shows up as "live" on the dashboard.
		let postWriteWarnings = [];
		// A game that is not installed through SteamCMD can still need it afterwards (tModLoader's Workshop mods).
		// The person agreed to the download when they pressed Create (see createServer).
		if (template.needsSteamCmd?.(params)) await ensureSteamCmd((msg) => log(msg));
		if (template.postWrite) {
			const result = await template.postWrite(p, {
				log,
				setStatus: (patch) => setStatus(jobId, patch),
			});
			if (result?.warnings?.length) postWriteWarnings = result.warnings;
		}

		const entry = template.buildServerEntry(p);
		// The text shown as the server's Session, when one was typed on the form; blank leaves it automatic (the public address and port).
		const label = typeof p.sessionLabel === "string" ? p.sessionLabel.replace(/\s+/g, " ").trim().slice(0, 100) : "";
		if (label) entry.sessionLabel = label;

		// Read the direct launch out of the script just written, so "no window"
		// is available for this server from the start. Not every game's script
		// can be read (Minecraft's is already hidden and doesn't need it), and
		// that's fine: those servers simply use the hidden mode.
		if (entry.type !== "minecraft" && entry.startScriptPath) {
			const found = deriveLaunch(entry.startScriptPath, { workingDir: entry.workingDir });
			if (found.ok) {
				entry.launch = found.launch;
				log("Direct launch details recorded (\"no window\" mode is available).");
			} else {
				log(`Direct launch not recorded: ${found.reason}`);
			}
		}
		// A game with a pack (games/<id>.toml) launches from the pack's argv, not from the script just written;
		// its install steps (copy_if_missing, ini_set) run here. Games without a pack keep the derived launch above.
		const pack = getPack(template.id);
		if (pack) {
			try {
				const installRoot = path.join(installDir, pack.install?.layout_root ?? "");
				const plan = planPack(pack, p, { installRoot });
				if (plan.secretsPending.length) {
					log(`Pack launch not used: ${plan.secretsPending.join(", ")} would be generated separately from the script.`);
				} else {
					await applyInstallSteps(plan, installRoot, log, {
						steamCmdExe: p.steamCmdExe,
						warn: (text) => postWriteWarnings.push(text),
					});
					const { argv: _argv, ...fromPack } = plan.launch;
					// Started directly from this data (no .bat) wherever the panel launches it.
					fromPack.fromPack = true;
					entry.launch = { ...(entry.launch ?? {}), ...fromPack };
					if (plan.stop) Object.assign(entry, plan.stop);
					log("Launch recorded from the game pack.");
				}
			} catch (e) {
				log(`Pack launch not used: ${e.message}`);
			}
		}
		// A small marker in the server's own folder, so that deleting it later can
		// confirm the folder really is one the panel made for this server. Shared
		// installs (extra ARK maps) don't get one: the folder isn't theirs alone.
		if (!template.sharedInstall) {
			await writeMarker(installDir, entry).catch((err) => log(`Couldn't write the folder marker: ${err.message}`));
		}
		log(`Registering "${entry.name}".`);
		await addServer(entry);

		if (template.patchAfterFirstBoot) {
			setStatus(jobId, { status: "first-boot" });
			log("Booting once to let the server generate its own default config...");
			await startServer(entry);
			// Give it a reasonable window to write its config, then stop it
			// again — this is a best-effort wait, not a guarantee.
			await new Promise((r) => setTimeout(r, 20_000));
			await stopServer(entry).catch(() => {});
			await new Promise((r) => setTimeout(r, 3_000));

			const patchPath = platform.path.join(scriptRelDir, template.patchAfterFirstBoot.relPath);
			const raw = await fs.readFile(patchPath, "utf8").catch(() => null);
			if (raw !== null) {
				const patched = template.patchAfterFirstBoot.apply(raw, p);
				await fs.writeFile(patchPath, patched, "utf8");
				log(`Patched ${patchPath} with the requested name/password.`);
			} else {
				log(
					`(Expected config at ${patchPath} wasn't created on first boot — set name/password manually via the config editor.)`,
				);
			}
		}

		setStatus(jobId, {
			status: "done",
			serverName: entry.name,
			warnings: [...installWarnings, ...postWriteWarnings],
		});
		log(`Done. "${entry.name}" is live — no API restart needed.`);
		if (postWriteWarnings.length > 0) {
			log(`WARNING: ${postWriteWarnings.length === 1 ? "1 thing needs" : `${postWriteWarnings.length} things need`} your attention (a mod that could not be fetched, or a note about this game); the warning${postWriteWarnings.length === 1 ? "" : "s"} are shown with the finished server.`);
		}
		logStream.end();

		// Get real status flowing immediately rather than making the
		// dashboard wait up to one full interval (7.5s) for the next
		// scheduled tick to reach the new entry.
		pollServers().catch(() => {});
		return;
	} catch (e) {
		setStatus(jobId, { status: "error", error: e.message });
		log(`ERROR: ${e.message}`);
	} finally {
		markJobDone(jobId);
		logStream.end();
	}
}

/**
 * @param {object} [deps]  stand-ins for tests: { zip: { fetchImpl, archive, scratchDir } } for a zipInstall template's download
 */
export async function createServer(templateId, rawParams, deps = {}) {
	const template = getTemplate(templateId);
	if (!template) throw new Error(`Unknown template: ${templateId}`);

	// These values are written into a start script or a settings file, line by line. A line break would end the line they belong
	// on and start another one of the sender's choosing.
	for (const [key, value] of Object.entries(rawParams ?? {})) {
		if (typeof value === "string" && /[\r\n\u0000]/.test(value)) throw new Error(`"${key}" can't contain a line break.`);
		// Text, numbers and yes/no only: anything else would be written into the script as "[object Object]".
		if (value !== null && typeof value === "object") throw new Error(`"${key}" has to be text or a number.`);
	}

	const suggested = await suggestParams(templateId);
	const ports = {};
	for (const portDef of template.ports) {
		ports[portDef.key] = Number(rawParams[portDef.key]) || suggested.ports[portDef.key];
	}

	await validateNewServer(template, rawParams.name, ports, suggested.sharedInstallDir);

	// Checked up front so it fails the request rather than dying partway
	// through a multi-gigabyte download.

	// Downloading a program from the internet is not something to do silently
	// as a side effect of pressing Create. The UI asks, then resends with
	// acceptSteamCmdDownload.
	const willInstall = (template.updateAppId && !(template.sharedInstall && suggested.sharedInstallDir)) || template.needsSteamCmd?.(rawParams);
	if (willInstall && !isSteamCmdInstalled() && rawParams.acceptSteamCmdDownload !== true) {
		const err = new Error(
			"SteamCMD isn't installed yet. It's Valve's official tool for downloading game servers, and needs to be downloaded once.",
		);
		err.code = "steamcmd-not-installed";
		throw err;
	}

	// The same goes for a game that comes from a GitHub release zip: nothing is fetched until the person has seen what, from where and
	// how big, and agreed (acceptZipDownload). The lookup only reads the release's details; a release the panel would refuse to
	// install is refused here, before the question.
	if (template.zipInstall && rawParams.acceptZipDownload !== true) {
		let details = { repo: template.zipInstall.repo, asset: template.zipInstall.asset };
		try {
			const found = await resolveRelease(template.zipInstall, { fetchImpl: deps.zip?.fetchImpl });
			details = { ...details, tag: found.tag, size: found.size, sizeText: describeSize(found.size) };
		} catch (e) {
			if (e.refusal) throw e;
			// GitHub can't be reached just now: ask anyway, without a size. The download itself would fail with the real reason.
		}
		const err = new Error(
			`${template.displayName} is downloaded from GitHub (${details.repo}, the file ${details.asset}${details.sizeText ? `, ${details.sizeText}` : ""}) and checked against the checksum GitHub publishes for it. Nothing is downloaded until you agree.`,
		);
		err.code = "zip-download-not-accepted";
		err.details = details;
		throw err;
	}

	// And a game from its maker's website: what, from which host, how big, and whether the maker publishes a checksum to check it by.
	if (template.webInstall && rawParams.acceptWebDownload !== true) {
		const label = template.webInstall.label ?? template.displayName;
		let details = { label };
		try {
			const found = await resolveWebDownload(template.webInstall, { fetchImpl: deps.web?.fetchImpl });
			details = { label, host: found.host, version: found.version, size: found.size, sizeText: describeWebSize(found.size), checksum: found.sha1 ? "SHA-1" : found.sha256 ? "SHA-256" : null };
		} catch (e) {
			if (e.refusal) throw e;
			// The maker's site can't be reached just now: ask anyway, without a size. The download itself would fail with the real reason.
		}
		// Files the game needs besides its own download (fixed in the template, so they are described without the network).
		const extras = describeWebExtras(template.webInstall);
		if (extras.length > 0) details.extras = extras;
		const extrasText = extras.map((x) => ` It also fetches ${x.label} (${x.sizeText}) from ${x.host}${x.why ? ` (${x.why})` : ""}; the panel checks its checksum and its ${x.signer} signature, and only unpacks it: nothing is installed on this PC.`).join("");
		const err = new Error(
			`${label} is downloaded from ${details.host ?? template.webInstall.hosts[0]}${details.sizeText ? ` (${details.sizeText})` : ""}. ${details.checksum ? `The panel checks it against the ${details.checksum} the maker publishes.` : details.host ? "The maker publishes no checksum for it, so it can't be checked; the panel shows the SHA-256 it computes." : ""}${extrasText} Nothing is downloaded until you agree.`,
		);
		err.code = "web-download-not-accepted";
		err.details = details;
		throw err;
	}

	if (template.requiresEula && rawParams.eulaAccepted !== true) {
		throw new Error("A Minecraft server can only be created once you accept Mojang's EULA (https://aka.ms/MinecraftEULA). Tick the box to accept it.");
	}

	const slug = slugify(rawParams.slug || rawParams.name);

	// Where this server goes: a folder chosen for it, else the panel-wide
	// setting. Shared installs (extra ARK maps) reuse the existing folder and
	// ignore both, since the game is already on disk.
	const reusingShared = Boolean(template.sharedInstall && suggested.sharedInstallDir);
	const parentDir = String(rawParams.installParent ?? "").trim() || getConfig().paths.serversRoot;
	if (!reusingShared) {
		const check = inspectFolder(parentDir);
		if (!check.ok) throw new Error(check.errors[0]);
	}
	const installDir = reusingShared
		? suggested.sharedInstallDir
		: platform.path.join(parentDir, slug);
	if (!reusingShared) {
		// Free space on the drive it's actually going to, not the first one tracked.
		assertStorageHeadroom(template.estimatedInstallBytes ?? 0, installDir);
	}
	// Always derived from this specific server's own name, never the shared
	// folder's slug — used for per-instance filenames/save-dir names so a
	// second ARK map added to the same shared install doesn't collide with
	// the first (see the "Writing start script" bug this caught).
	const instanceSlug = slugify(rawParams.name);

	// Where the session field is the address players join by, a blank one is the public address and the game port.
	const autoSession = template.sessionIsAddress && !String(rawParams.sessionName ?? "").trim() && getConfig().network.publicAddress && ports.port;
	const params = {
		...rawParams,
		...(autoSession ? { sessionName: `${getConfig().network.publicAddress}:${ports.port}` } : {}),
		...ports,
		slug,
		instanceSlug,
		installDir,
		rconPassword: rawParams.rconPassword || suggested.rconPassword,
		sharedInstallDir: template.sharedInstall ? suggested.sharedInstallDir : null,
	};

	// Lets a template re-derive params server-side from something it doesn't
	// trust the client to have echoed back correctly (e.g. the Minecraft
	// modpack template re-reading modloader family/version from the actual
	// saved manifest.json rather than whatever the client's form state said).
	if (template.resolveParams) {
		Object.assign(params, await template.resolveParams(rawParams));
	}

	const jobId = `${slug}-${Date.now()}`;
	// The id is part of the job itself, so whoever has the job (a poll, the file kept for after a restart) can say which one it is.
	jobs.set(jobId, { jobId, status: "queued", template: templateId, name: rawParams.name });
	await saveJobState(jobId, jobs.get(jobId));

	// Fire and forget — the caller polls getJob(jobId) for progress.
	runJob(jobId, template, params, deps).catch((e) => {
		setStatus(jobId, { status: "error", error: e.message });
	});

	return jobId;
}

import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { promises as fs } from "node:fs";
import path from "node:path";
import AdmZip from "adm-zip";
import { getConfig } from "../config/configStore.js";
import { platform } from "../platform/index.js";

// The download URL is pinned in code (platform.steamcmd): it's the official distribution point, and
// a settable download URL in an admin tool is an obvious footgun.

let inFlight = null;

async function download(url) {
	const res = await fetch(url, { redirect: "follow" });
	if (!res.ok) throw new Error(`Download failed: HTTP ${res.status}`);
	return Buffer.from(await res.arrayBuffer());
}

/** Unpack the downloaded archive into dir: a zip on Windows, a .tar.gz (through the system tar) on Linux. */
async function extractSteamCmd(buffer, dir) {
	const { exeName, archive } = platform.steamcmd;
	if (archive === "tgz") {
		// gzip magic bytes: a captive portal or error page would otherwise fail much later and more confusingly.
		if (buffer.length < 1024 || buffer[0] !== 0x1f || buffer[1] !== 0x8b) throw new Error("Downloaded file is not a gzip archive.");
		const tgz = path.join(dir, "steamcmd_linux.tar.gz");
		await fs.writeFile(tgz, buffer);
		await new Promise((resolve, reject) => {
			const tar = spawn("tar", ["-xzf", tgz, "-C", dir]);
			tar.on("error", (e) => reject(new Error(`Couldn't run tar: ${e.message}`)));
			tar.on("exit", (code) => (code === 0 ? resolve() : reject(new Error(`tar exited with code ${code}.`))));
		});
		await fs.rm(tgz, { force: true });
		await fs.chmod(path.join(dir, exeName), 0o755).catch(() => {});
		return;
	}
	if (buffer.length < 1024 || buffer[0] !== 0x50 || buffer[1] !== 0x4b) throw new Error("Downloaded file is not a zip archive.");
	const zip = new AdmZip(buffer);
	if (!zip.getEntries().some((e) => e.entryName.toLowerCase() === exeName)) throw new Error(`Archive did not contain ${exeName}.`);
	zip.extractAllTo(dir, true);
}

async function installSteamCmd(targetExe, log) {
	const dir = path.dirname(targetExe);
	await fs.mkdir(dir, { recursive: true });

	const libs = platform.missingSteamLibs?.();
	if (libs) log(libs);

	log(`Downloading SteamCMD from Valve (${platform.steamcmd.url})...`);
	await extractSteamCmd(await download(platform.steamcmd.url), dir);
	if (!existsSync(targetExe)) {
		throw new Error(`Extraction did not produce ${targetExe}.`);
	}

	// First run bootstraps itself (pulls down the rest of the client). Doing it
	// now, with output in the job log, beats it happening silently inside the
	// first real install where it looks like a hang.
	log("Running SteamCMD once to let it self-update (this takes a minute)...");
	await new Promise((resolve) => {
		const child = spawn(targetExe, ["+quit"], { windowsHide: true });
		child.stdout?.on("data", (d) => log(d.toString().trimEnd()));
		child.stderr?.on("data", (d) => log(d.toString().trimEnd()));
		child.on("error", resolve);
		child.on("exit", resolve);
	});

	log("SteamCMD is ready.");
	return targetExe;
}

/**
 * Path to a usable steamcmd.exe, installing it on first use.
 * Concurrent callers share one install rather than racing into the same folder.
 */
export function ensureSteamCmd(log = () => {}) {
	const target = getConfig().paths.steamCmdPath;
	if (existsSync(target)) return Promise.resolve(target);

	if (!inFlight) {
		inFlight = installSteamCmd(target, log).finally(() => {
			inFlight = null;
		});
	}
	return inFlight;
}

/**
 * The steamcmd.exe to run for a server. Prefers the path the entry recorded
 * (imported servers keep their own), but falls back to the managed copy when
 * that file isn't there — which also heals entries created before the
 * recorded path was fixed.
 */
export function resolveSteamCmdFor(recordedPath) {
	if (recordedPath && existsSync(recordedPath)) return recordedPath;
	return getConfig().paths.steamCmdPath;
}

export function isSteamCmdInstalled() {
	return existsSync(getConfig().paths.steamCmdPath);
}

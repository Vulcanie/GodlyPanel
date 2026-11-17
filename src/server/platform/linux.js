import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";

// Linux implementation of the platform interface (see index.js): /proc for process questions, signals for stopping,
// detached process groups for servers that outlive the panel. Headless: no windows, no tray.

const SAFE_NAME = /^[A-Za-z0-9._ -]{1,80}$/;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const readText = (p) => {
	try {
		return fs.readFileSync(p, "utf8");
	} catch {
		return null;
	}
};

/** Split a command-line string into arguments, honouring double and single quotes (what a shell would do, minus expansion). */
export function tokenizeArgs(text) {
	const out = [];
	let cur = "";
	let quote = null;
	let has = false;
	for (const ch of String(text ?? "")) {
		if (quote) {
			if (ch === quote) quote = null;
			else cur += ch;
		} else if (ch === '"' || ch === "'") {
			quote = ch;
			has = true;
		} else if (/\s/.test(ch)) {
			if (has || cur) out.push(cur);
			cur = "";
			has = false;
		} else {
			cur += ch;
			has = true;
		}
	}
	if (has || cur) out.push(cur);
	return out;
}

/** Parse /proc/<pid>/stat: the name sits in parentheses and may contain spaces, so split after the last ")". */
export function parseStat(text) {
	const close = String(text).lastIndexOf(")");
	if (close < 0) return null;
	const rest = String(text).slice(close + 2).split(" ");
	return { state: rest[0], ppid: Number(rest[1]), pgrp: Number(rest[2]), ticks: Number(rest[11]) + Number(rest[12]) };
}

function readProcess(pid) {
	const dir = `/proc/${pid}`;
	const stat = parseStat(readText(`${dir}/stat`) ?? "");
	if (!stat) return null;
	if (stat.state === "Z") return null; // a zombie is already dead
	const comm = (readText(`${dir}/comm`) ?? "").trim();
	let exe = null;
	try {
		exe = fs.readlinkSync(`${dir}/exe`).replace(/ \(deleted\)$/, "");
	} catch {}
	const cmdline = (readText(`${dir}/cmdline`) ?? "").split("\0").filter(Boolean);
	const name = (exe && path.posix.basename(exe)) || (cmdline[0] && path.posix.basename(cmdline[0])) || comm;
	if (!name) return null;
	return { pid, name, comm, path: exe, ppid: stat.ppid, pgrp: stat.pgrp, ticks: stat.ticks, ...(cmdline.length ? { commandLine: cmdline.join(" ") } : {}) };
}

function scan() {
	let entries;
	try {
		entries = fs.readdirSync("/proc");
	} catch {
		return null;
	}
	const out = [];
	for (const e of entries) {
		if (!/^\d+$/.test(e)) continue;
		const p = readProcess(Number(e));
		if (p) out.push(p);
	}
	return out;
}

/** Listening TCP ports by owning pid, from /proc/net/tcp{,6} (state 0A) matched to the sockets each process holds open. */
export function parseListenInodes(text) {
	const out = [];
	for (const line of String(text ?? "").split("\n").slice(1)) {
		const f = line.trim().split(/\s+/);
		if (f.length < 10 || f[3] !== "0A") continue;
		const port = parseInt(f[1].split(":")[1], 16);
		if (Number.isInteger(port)) out.push({ port, inode: f[9] });
	}
	return out;
}

function listeningPortsByPid(pids) {
	const byInode = new Map();
	for (const file of ["/proc/net/tcp", "/proc/net/tcp6"]) for (const { port, inode } of parseListenInodes(readText(file))) byInode.set(inode, port);
	const result = new Map();
	if (byInode.size === 0) return result;
	for (const pid of pids) {
		let fds;
		try {
			fds = fs.readdirSync(`/proc/${pid}/fd`);
		} catch {
			continue;
		}
		for (const fd of fds) {
			let target;
			try {
				target = fs.readlinkSync(`/proc/${pid}/fd/${fd}`);
			} catch {
				continue;
			}
			const m = target.match(/^socket:\[(\d+)\]$/);
			if (m && byInode.has(m[1])) result.set(pid, [...new Set([...(result.get(pid) ?? []), byInode.get(m[1])])]);
		}
	}
	return result;
}

const cpuTicks = () => new Map((scan() ?? []).map((p) => [p.pid, p.ticks]));
const TICKS_PER_SECOND = 100; // CLK_TCK is 100 on every mainstream Linux
const PAGE_BYTES = 4096;

const strip = ({ comm, ppid, pgrp, ticks, ...rest }) => rest;

export const linux = {
	id: "linux",
	/** The path flavour for server file paths (installDir, scripts, config files). */
	path: path.posix,
	features: {
		windowControl: false,
		firewallRules: false, // advice only
		tray: false,
		selfUpdate: false,
		dataDirLockdown: true,
		systemd: true,
	},

	/** XDG data directory for the panel when GHP_DATA_DIR is not set. */
	defaultDataDir() {
		const base = process.env.XDG_DATA_HOME || path.join(os.homedir(), ".local", "share");
		return path.join(base, "godlypanel");
	},
	shellExe: "/bin/sh",
	cloudflared: {
		assetName: "cloudflared-linux-amd64",
		exeName: "cloudflared",
		magic: [0x7f, 0x45], // ELF
		kind: "a Linux program",
		systemCandidates: () => ["/usr/local/bin/cloudflared", "/usr/bin/cloudflared", path.join(os.homedir(), ".local", "bin", "cloudflared")],
	},
	steamcmd: { exeName: "steamcmd.sh", url: "https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz", archive: "tgz" },

	/** SteamCMD is a 32-bit program: is the 32-bit C library installed? Returns a fix hint when it is not, null when fine. */
	missingSteamLibs() {
		const found = ["/lib32/libc.so.6", "/usr/lib32/libc.so.6", "/lib/i386-linux-gnu/libc.so.6", "/usr/lib/i386-linux-gnu/libc.so.6"].some((p) => fs.existsSync(p));
		return found ? null : "SteamCMD needs 32-bit libraries. On Debian/Ubuntu: sudo dpkg --add-architecture i386 && sudo apt update && sudo apt install lib32gcc-s1 lib32stdc++6";
	},

	async listProcesses() {
		const all = scan();
		return all ? all.map(strip) : null;
	},

	async listProcessesByName(imageName) {
		if (!SAFE_NAME.test(String(imageName ?? ""))) return [];
		const all = scan();
		if (!all) return null;
		const wanted = imageName.toLowerCase();
		return all
			.filter((p) => p.name.toLowerCase() === wanted || p.comm.toLowerCase() === wanted.slice(0, 15))
			.map(strip);
	},

	async processNameSnapshot() {
		const all = scan();
		if (!all) return null;
		const names = new Set();
		for (const p of all) {
			names.add(p.name.toLowerCase());
			if (p.comm) names.add(p.comm.toLowerCase());
		}
		return names;
	},

	/** The ids of programs listening (TCP) on these ports. */
	async portOwners(ports) {
		const wanted = new Set([...new Set(ports)].filter((p) => Number.isInteger(p) && p > 0 && p < 65536));
		if (wanted.size === 0) return [];
		const byPid = listeningPortsByPid((scan() ?? []).map((p) => p.pid));
		return [...byPid].filter(([, list]) => list.some((port) => wanted.has(port))).map(([pid]) => pid);
	},

	async imageNameOf(pid) {
		return readProcess(pid)?.name ?? null;
	},

	/**
	 * SIGTERM (`force` false) or SIGKILL (`force` true). When the panel started the process detached it leads its own
	 * process group, so the signal goes to the whole group. Resolves { error, stdout, stderr }; never rejects.
	 */
	async terminate(pid, { force = false } = {}) {
		const signal = force ? "SIGKILL" : "SIGTERM";
		const info = readProcess(pid);
		const target = info && info.pgrp === pid ? -pid : pid;
		try {
			process.kill(target, signal);
			return { error: null, stdout: "", stderr: "" };
		} catch (error) {
			return { error, stdout: "", stderr: String(error?.message ?? error) };
		}
	},

	/** End a process and every descendant of it. Fire-and-forget. */
	killTree(pid) {
		const all = scan() ?? [];
		const kids = new Map();
		for (const p of all) kids.set(p.ppid, [...(kids.get(p.ppid) ?? []), p.pid]);
		const order = [];
		const walk = (id) => {
			for (const c of kids.get(id) ?? []) walk(c);
			order.push(id);
		};
		walk(pid);
		for (const id of order) {
			try {
				process.kill(id, "SIGKILL");
			} catch {}
		}
	},

	/**
	 * Start the server program detached (its own session and process group) with output going to the log.
	 * @returns {{ child, viaCmd: boolean }}  viaCmd is always false: nothing wraps the program, so child.pid is the server.
	 */
	spawnServer({ launch, fd, cwd, env }) {
		const argv = Array.isArray(launch.argv) ? launch.argv : tokenizeArgs(launch.args);
		const child = spawn(launch.exe, argv, { cwd, env, detached: true, stdio: ["ignore", fd, fd] });
		return { child, viaCmd: false };
	},

	/**
	 * CPU and memory of every process, sampled over one second:
	 * { ProcessId, Name, CpuPercent (of one core, divided by the core count like Task Manager), RamMB, CommandLine, ListeningPorts }.
	 */
	async sampleProcesses() {
		const before = cpuTicks();
		const t0 = Date.now();
		await sleep(1000);
		const all = scan();
		if (!all) throw new Error("/proc is not readable");
		const seconds = Math.max(0.1, (Date.now() - t0) / 1000);
		const cores = os.cpus().length || 1;
		const ports = listeningPortsByPid(all.map((p) => p.pid));
		return all.map((p) => {
			const prev = before.get(p.pid);
			const cpu = prev == null ? 0 : ((p.ticks - prev) / TICKS_PER_SECOND / seconds) * 100;
			const statm = (readText(`/proc/${p.pid}/statm`) ?? "").split(" ");
			const rss = Number(statm[1]) * PAGE_BYTES;
			return {
				ProcessId: p.pid,
				Name: p.name,
				CpuPercent: Math.round((Math.max(0, cpu) / cores) * 10) / 10,
				RamMB: Math.round(((Number.isFinite(rss) ? rss : 0) / 1048576) * 10) / 10,
				CommandLine: p.commandLine ?? null,
				ListeningPorts: ports.get(p.pid) ?? [],
			};
		});
	},

	/**
	 * Which firewall tool is on this machine and the commands that would open the ports. The panel never runs them (it does not run as root).
	 * @param {{port:number, protocol:"TCP"|"UDP"}[]} ports
	 */
	firewallAdvice(ports) {
		const has = (...candidates) => candidates.some((p) => fs.existsSync(p));
		const list = (ports ?? []).filter((p) => Number.isInteger(p.port) && p.port > 0 && p.port < 65536 && (p.protocol === "TCP" || p.protocol === "UDP"));
		let tool = "none";
		if (has("/usr/sbin/ufw", "/sbin/ufw", "/usr/bin/ufw")) tool = "ufw";
		else if (has("/usr/bin/firewall-cmd", "/bin/firewall-cmd")) tool = "firewalld";
		else if (has("/usr/sbin/nft", "/sbin/nft", "/usr/bin/nft")) tool = "nftables";
		const lower = (p) => p.protocol.toLowerCase();
		const commands = list.map((p) => {
			if (tool === "ufw") return `sudo ufw allow ${p.port}/${lower(p)}`;
			if (tool === "firewalld") return `sudo firewall-cmd --permanent --add-port=${p.port}/${lower(p)}`;
			if (tool === "nftables") return `sudo nft add rule inet filter input ${lower(p)} dport ${p.port} accept`;
			return null;
		}).filter(Boolean);
		if (tool === "firewalld" && commands.length) commands.push("sudo firewall-cmd --reload");
		return { tool, commands };
	},

	/** Nothing wraps the server on Linux, so there is no child to look for. */
	async findChildPid(parentPid, imageName) {
		await sleep(0);
		const kid = (scan() ?? []).find((p) => p.ppid === parentPid && p.name.toLowerCase() === String(imageName).toLowerCase());
		return kid?.pid ?? null;
	},
};

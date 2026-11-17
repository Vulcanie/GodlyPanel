import { execFile, spawn } from "node:child_process";
import path from "node:path";
import { resolveResource } from "../../shared/resources.js";

// Windows implementation of the platform interface (see index.js). Everything here is the code that used to sit inside the
// services, moved unchanged: the services call this through `platform`, so Windows behaves exactly as before.

const SAFE_NAME = /^[A-Za-z0-9._ -]{1,80}$/;

// Windows' own command interpreter, by full path (a PATH that lists Git's Unix tools first must not change it).
export const COMSPEC = process.env.ComSpec || path.join(process.env.SystemRoot || "C:/Windows", "System32", "cmd.exe");

const LISTING_QUERY = "Get-CimInstance Win32_Process | Select-Object ProcessId, Name, ExecutablePath, CommandLine | ConvertTo-Json -Compress";

/**
 * Would cmd pass this command-line text to the program exactly as written? Inside quotes, & | < > ^ mean nothing
 * to cmd, so quoted arguments such as -ServerName="My Server" are fine; outside quotes they are cmd's own
 * operators. A percent sign is expanded as a variable wherever it is, and an odd number of quotes leaves the
 * rest of the line quoted.
 */
export function cmdSafe(text) {
	const s = String(text);
	if (s.includes("%") || /[\r\n]/.test(s)) return false;
	if ((s.match(/"/g) ?? []).length % 2 !== 0) return false;
	return !/[&|<>^]/.test(s.replace(/"[^"]*"/g, ""));
}

export const win32 = {
	id: "windows",
	/** The path flavour for server file paths (installDir, scripts, config files). */
	path: path.win32,
	features: {
		windowControl: true, // hide / minimise / focus a server's console window
		firewallRules: true, // the panel can add Windows Firewall rules
		tray: true,
		selfUpdate: true,
		dataDirLockdown: true,
		systemd: false,
	},
	/** cloudflared: the release asset, the program name, and where an installed copy usually is. */
	cloudflared: {
		assetName: "cloudflared-windows-amd64.exe",
		exeName: "cloudflared.exe",
		magic: [0x4d, 0x5a], // "MZ"
		kind: "a Windows program",
		systemCandidates: () => [
			path.join(process.env["ProgramFiles(x86)"] ?? "C:\\Program Files (x86)", "cloudflared", "cloudflared.exe"),
			path.join(process.env.ProgramFiles ?? "C:\\Program Files", "cloudflared", "cloudflared.exe"),
			path.join(process.env.LOCALAPPDATA ?? "", "Microsoft", "WinGet", "Links", "cloudflared.exe"),
		],
	},
	/** Windows keeps the old default (<cwd>/data); null means "no platform default". */
	defaultDataDir: () => null,
	shellExe: COMSPEC,
	/** SteamCMD distribution: pinned in code (an admin tool should not have a settable download URL). */
	steamcmd: { exeName: "steamcmd.exe", url: "https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip", archive: "zip" },

	/** Every running process as { pid, name, path, commandLine? }, or null when it could not be found out. */
	listProcesses() {
		return new Promise((resolve) => {
			execFile(
				"powershell",
				["-NoProfile", "-NonInteractive", "-Command", LISTING_QUERY],
				{ windowsHide: true, timeout: 20_000, maxBuffer: 32 * 1024 * 1024 },
				(error, stdout) => {
					if (error) return resolve(null);
					try {
						const parsed = JSON.parse(stdout);
						resolve(
							(Array.isArray(parsed) ? parsed : [parsed])
								.filter((p) => Number.isInteger(p?.ProcessId) && p.Name)
								.map((p) => ({ pid: p.ProcessId, name: String(p.Name), path: p.ExecutablePath || null, ...(p.CommandLine ? { commandLine: String(p.CommandLine) } : {}) })),
						);
					} catch {
						resolve(null);
					}
				},
			);
		});
	},

	/** Running processes with this image name as { pid, path, commandLine? }; [] for an unsafe name, null when the lookup failed. */
	listProcessesByName(imageName) {
		return new Promise((resolve) => {
			if (!SAFE_NAME.test(String(imageName ?? ""))) return resolve([]);
			execFile(
				"powershell",
				[
					"-NoProfile",
					"-NonInteractive",
					"-Command",
					`Get-CimInstance Win32_Process -Filter "Name='${imageName.replace(/'/g, "''")}'" | ForEach-Object { "$($_.ProcessId)|$($_.ExecutablePath)|$($_.CommandLine -replace '\\r?\\n',' ')" }`,
				],
				{ windowsHide: true, timeout: 15000 },
				(error, stdout) => {
					if (error) return resolve(null);
					resolve(
						String(stdout)
							.split(/\r?\n/)
							.filter(Boolean)
							.map((line) => {
								const [pid, exe, ...rest] = line.split("|");
								const commandLine = rest.join("|");
								return { pid: Number(pid), path: exe || null, ...(commandLine ? { commandLine } : {}) };
							})
							.filter((p) => Number.isInteger(p.pid)),
					);
				},
			);
		});
	},

	/** A Set of every running program's lowercase image name, or null when it could not be found out. */
	processNameSnapshot() {
		return new Promise((resolve) => {
			// execFile, no shell: the image name never gets interpolated into a command line.
			execFile("tasklist", ["/FO", "CSV", "/NH"], { windowsHide: true, timeout: 8000, maxBuffer: 16 * 1024 * 1024 }, (error, stdout) => {
				if (error) {
					console.warn("[process-check] tasklist failed:", error.message);
					return resolve(null);
				}
				const names = new Set();
				for (const line of stdout.split("\n")) {
					const match = line.match(/^"([^"]*)"/);
					if (match) names.add(match[1].toLowerCase());
				}
				resolve(names);
			});
		});
	},

	/** CPU and memory of every process (two perf-counter samples a second apart): { ProcessId, Name, CpuPercent, RamMB, CommandLine, ListeningPorts }. Rejects when it could not be taken. */
	sampleProcesses() {
		return new Promise((resolve, reject) => {
			execFile(
				"powershell",
				["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", resolveResource("scripts/process-resource-sample.ps1")],
				// Two CIM queries and a one-second pause; a busy machine can take well over 8s, so the limit sits just under the 15s poll.
				{ windowsHide: true, timeout: 14000, maxBuffer: 10 * 1024 * 1024 },
				(error, stdout) => {
					if (error) return reject(error.killed ? new Error("the process sampler took longer than 14s") : error);
					try {
						resolve(JSON.parse(stdout));
					} catch (e) {
						reject(new Error(`Failed to parse process sample: ${e.message}`));
					}
				},
			);
		});
	},

	/**
	 * The ids of programs listening (TCP) on these ports. A server's own ports are a sure way to tell which of
	 * several Java programs is its own, where the command line has nothing that says so.
	 */
	portOwners(ports) {
		const wanted = [...new Set(ports)].filter((p) => Number.isInteger(p) && p > 0 && p < 65536);
		if (wanted.length === 0) return Promise.resolve([]);
		return new Promise((resolve) => {
			execFile(
				"powershell.exe",
				["-NoProfile", "-NonInteractive", "-Command", `(Get-NetTCPConnection -State Listen -LocalPort ${wanted.join(",")} -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique) -join ','`],
				{ windowsHide: true, timeout: 15_000 },
				(error, stdout) => resolve(error ? [] : String(stdout).trim().split(",").map(Number).filter((n) => Number.isInteger(n) && n > 0)),
			);
		});
	},

	/** The image name of the process with this id, or null when there is none. */
	imageNameOf(pid) {
		return new Promise((resolve) => {
			execFile("tasklist", ["/FI", `PID eq ${pid}`, "/FO", "CSV", "/NH"], { windowsHide: true, timeout: 5000 }, (error, stdout) => {
				if (error) return resolve(null);
				resolve(stdout.match(/^"([^"]*)"/)?.[1] ?? null);
			});
		});
	},

	/**
	 * Ask a process to close (`force` false: taskkill's close request) or end it and everything it started (`force` true).
	 * Resolves { error, stdout, stderr }; never rejects. No shell is involved.
	 */
	terminate(pid, { force = false } = {}) {
		return new Promise((resolve) => {
			execFile("taskkill", ["/PID", String(pid), ...(force ? ["/T", "/F"] : [])], { windowsHide: true }, (error, stdout, stderr) => resolve({ error, stdout, stderr }));
		});
	},

	/** End a process and everything it started. Fire-and-forget. */
	killTree(pid) {
		execFile("taskkill", ["/PID", String(pid), "/T", "/F"], { windowsHide: true }, () => {});
	},

	/**
	 * Start the server program for "no window" mode. Through a hidden `cmd` when its arguments are safe for cmd, so a console program
	 * gets a console with no window; otherwise directly with the arguments passed verbatim.
	 * @returns {{ child, viaCmd: boolean }}
	 */
	spawnServer({ launch, logFile, fd, cwd, env, closeFd }) {
		const viaCmd = cmdSafe(launch.args ?? "") && !/["%]/.test(launch.exe) && !/["%]/.test(logFile);
		let child;
		if (viaCmd) {
			closeFd(); // cmd opens the log itself, below.
			// With /s, cmd drops the first and last quote of the line and runs the rest exactly as written.
			const line = `""${launch.exe}"${launch.args ? ` ${launch.args}` : ""} >> "${logFile}" 2>&1"`;
			child = spawn(COMSPEC, ["/d", "/s", "/c", line], { cwd, env, windowsHide: true, windowsVerbatimArguments: true, stdio: "ignore" });
		} else {
			child = spawn(launch.exe, launch.args ? [launch.args] : [], {
				cwd,
				env,
				detached: true, // Its own process group: outlives the panel, as servers should.
				windowsHide: true,
				// The tail of the start line, exactly as the script had it. Node would otherwise re-quote each piece, which changes
				// what the game sees for things like -Key="a b"; and in this mode it also stops quoting the program path, so that's
				// supplied quoted, or a game in a folder with a space in its name receives a corrupted command line.
				windowsVerbatimArguments: true,
				argv0: `"${launch.exe}"`,
				stdio: ["ignore", fd, fd],
			});
		}
		return { child, viaCmd };
	},

	/** The process id of a child of `parentPid` with this program name, waiting a while for it to appear. Null if it doesn't. */
	findChildPid(parentPid, imageName) {
		return new Promise((resolve) => {
			// Only an ordinary program name is put into the command.
			if (!Number.isInteger(parentPid) || !/^[A-Za-z0-9 ._()+-]+$/.test(imageName)) return resolve(null);
			const script = `$end=(Get-Date).AddSeconds(25); do { $c = Get-CimInstance Win32_Process -Filter "ParentProcessId=${parentPid}" | Where-Object { $_.Name -ieq '${imageName}' } | Select-Object -First 1; if ($c) { $c.ProcessId; exit 0 }; Start-Sleep -Milliseconds 300 } while ((Get-Date) -lt $end); exit 1`;
			execFile("powershell", ["-NoProfile", "-NonInteractive", "-Command", script], { windowsHide: true, timeout: 40_000 }, (error, stdout) => {
				const id = Number(String(stdout).trim().split(/\s+/)[0]);
				resolve(!error && Number.isInteger(id) && id > 0 ? id : null);
			});
		});
	},
};

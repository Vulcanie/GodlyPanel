import readline from "node:readline";

// The line to the desktop shell (ADR-016). Under Electron the API is a forked child and `process.send` is the channel. Under the
// Tauri shell and `godlystack` it is a plain child, so the same messages travel as JSON lines: shell to API on stdin, API to shell
// on stdout as lines that start with PREFIX (everything else on stdout is ordinary log text).
//
// Switched on by GHP_SHELL_IPC=stdio. When stdin closes the shell is gone, so the API is told to shut down (nothing else would).

export const PREFIX = "@@gp ";

/**
 * @param {{ proc?: any, env?: Record<string, string|undefined> }} [options]
 */
export function createShellChannel({ proc = process, env = process.env } = {}) {
	const stdio = env.GHP_SHELL_IPC === "stdio";
	/** @type {Set<(msg: any) => void>} */
	const listeners = new Set();
	let reading = false;

	const deliver = (msg) => {
		for (const fn of [...listeners]) fn(msg);
	};

	function startReading() {
		if (reading) return;
		reading = true;
		if (typeof proc.send === "function") {
			proc.on("message", deliver);
			return;
		}
		if (!stdio) return;
		const rl = readline.createInterface({ input: proc.stdin });
		rl.on("line", (line) => {
			let msg;
			try {
				msg = JSON.parse(line);
			} catch {
				return;
			}
			if (msg && typeof msg === "object") deliver(msg);
		});
		rl.on("close", () => deliver({ type: "shutdown", reason: "shell channel closed" }));
	}

	return {
		/** Is there a shell to talk to? */
		attached: () => typeof proc.send === "function" || stdio,
		/** Send one message; false when there is no shell. */
		send(msg) {
			if (typeof proc.send === "function") {
				proc.send(msg);
				return true;
			}
			if (stdio) {
				proc.stdout.write(`${PREFIX}${JSON.stringify(msg)}\n`);
				return true;
			}
			return false;
		},
		/** Listen for the shell's messages. Returns the function that stops listening. */
		on(fn) {
			listeners.add(fn);
			startReading();
			return () => listeners.delete(fn);
		},
	};
}

export const shell = createShellChannel();

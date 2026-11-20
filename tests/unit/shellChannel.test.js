import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { createShellChannel, PREFIX } from "../../src/server/services/shellChannel.js";

// The line to the desktop shell: IPC under Electron, JSON lines on stdin/stdout under the Tauri shell and `godlystack`.

function stdioProc() {
	const proc = new EventEmitter();
	proc.stdin = new PassThrough();
	proc.stdout = new PassThrough();
	return proc;
}

describe("shell channel", () => {
	it("is not attached to anything for a plain run", () => {
		const channel = createShellChannel({ proc: stdioProc(), env: {} });
		assert.equal(channel.attached(), false);
		assert.equal(channel.send({ type: "ready" }), false);
	});

	it("uses process.send when the API is a forked child (Electron)", () => {
		const proc = new EventEmitter();
		const sent = [];
		proc.send = (m) => sent.push(m);
		const channel = createShellChannel({ proc, env: {} });
		assert.equal(channel.attached(), true);
		channel.send({ type: "ready", port: 1 });
		assert.deepEqual(sent, [{ type: "ready", port: 1 }]);
		const got = [];
		channel.on((m) => got.push(m));
		proc.emit("message", { type: "shutdown" });
		assert.deepEqual(got, [{ type: "shutdown" }]);
	});

	it("writes a prefixed JSON line on stdout in stdio mode", () => {
		const proc = stdioProc();
		const channel = createShellChannel({ proc, env: { GHP_SHELL_IPC: "stdio" } });
		assert.equal(channel.attached(), true);
		channel.send({ type: "notify", title: "a", body: "b" });
		assert.equal(proc.stdout.read().toString(), `${PREFIX}{"type":"notify","title":"a","body":"b"}\n`);
	});

	it("reads one message per stdin line, skips noise, and tells the API to shut down when stdin closes", async () => {
		const proc = stdioProc();
		const channel = createShellChannel({ proc, env: { GHP_SHELL_IPC: "stdio" } });
		const got = [];
		channel.on((m) => got.push(m));
		proc.stdin.write('{"type":"query-active-jobs"}\nnot json\n{"type":"update-refused","reason":"busy"}\n');
		proc.stdin.end();
		await new Promise((resolve) => setTimeout(resolve, 50));
		assert.deepEqual(got.map((m) => m.type), ["query-active-jobs", "update-refused", "shutdown"]);
		assert.equal(got[1].reason, "busy");
	});

	it("stops delivering to a listener that unsubscribed", async () => {
		const proc = stdioProc();
		const channel = createShellChannel({ proc, env: { GHP_SHELL_IPC: "stdio" } });
		const got = [];
		const off = channel.on((m) => got.push(m));
		off();
		proc.stdin.write('{"type":"x"}\n');
		await new Promise((resolve) => setTimeout(resolve, 30));
		assert.deepEqual(got, []);
	});
});

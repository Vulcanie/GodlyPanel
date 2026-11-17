import { describe, it, beforeEach, afterEach } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

// paths.js reads these once when it loads.
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "trusted-proxy-"));
process.env.GHP_DATA_DIR = dir;
process.env.GHP_SECRETS_DIR = path.join(dir, "secrets");
const { forwardedIdentity, parseIdentity, resetTrustedProxyForTests, IDENTITY_HEADER, KEY_HEADER } = await import(
	"../../src/server/middleware/trustedProxy.js"
);

const KEY = "k".repeat(64);
const identity = { id: "u1", username: "ann", role: "moderator", servers: ["a"], serverRoles: { a: "r-1" }, sid: "s1" };
const req = (over = {}) => {
	const key = "key" in over ? over.key : KEY;
	const ident = "ident" in over ? over.ident : identity;
	const addr = "addr" in over ? over.addr : "127.0.0.1";
	return {
		headers: {
			...(ident === undefined ? {} : { [IDENTITY_HEADER]: typeof ident === "string" ? ident : JSON.stringify(ident) }),
			...(key === undefined ? {} : { [KEY_HEADER]: key }),
		},
		socket: { remoteAddress: addr },
	};
};
const opts = (over = {}) => ({ getKey: () => KEY, reloadKey: () => "", now: 10_000, ...over });

describe("forwardedIdentity", () => {
	beforeEach(() => {
		resetTrustedProxyForTests();
		process.env.GP_TRUSTED_PROXY = "1";
	});
	afterEach(() => {
		delete process.env.GP_TRUSTED_PROXY;
	});

	it("builds the user from a valid identity and key on loopback", () => {
		const got = forwardedIdentity(req(), opts());
		assert.deepEqual(got, { sid: "s1", user: { id: "u1", username: "ann", role: "moderator", servers: ["a"], serverRoles: { a: "r-1" } } });
	});

	it("accepts the IPv6 and mapped loopback forms", () => {
		assert.ok(forwardedIdentity(req({ addr: "::1" }), opts()));
		assert.ok(forwardedIdentity(req({ addr: "::ffff:127.0.0.1" }), opts()));
	});

	it("does nothing when trust mode is off", () => {
		delete process.env.GP_TRUSTED_PROXY;
		assert.equal(forwardedIdentity(req(), opts()), null);
	});

	it("refuses a wrong, missing or empty key", () => {
		assert.equal(forwardedIdentity(req({ key: "nope" }), opts()), null);
		assert.equal(forwardedIdentity(req({ key: undefined }), opts()), null);
		assert.equal(forwardedIdentity(req({ key: "" }), opts()), null);
	});

	it("refuses a request from anywhere but this machine, even with the right key", () => {
		assert.equal(forwardedIdentity(req({ addr: "192.168.1.9" }), opts()), null);
		assert.equal(forwardedIdentity(req({ addr: "" }), opts()), null);
	});

	it("refuses when no key has been made yet", () => {
		assert.equal(forwardedIdentity(req(), opts({ getKey: () => "" })), null);
	});

	it("re-reads the key once if it changed on disk, and not again within two seconds", () => {
		let reloads = 0;
		const o = opts({ getKey: () => "stale", reloadKey: () => (reloads++, KEY) });
		assert.ok(forwardedIdentity(req(), o));
		assert.equal(reloads, 1);
		assert.equal(forwardedIdentity(req({ key: "wrong" }), { ...o, now: 10_500 }), null);
		assert.equal(reloads, 1);
		assert.ok(forwardedIdentity(req(), { ...o, now: 13_000 }));
		assert.equal(reloads, 2);
	});

	it("refuses a missing or malformed identity", () => {
		assert.equal(forwardedIdentity(req({ ident: undefined }), opts()), null);
		assert.equal(forwardedIdentity(req({ ident: "{not json" }), opts()), null);
	});
});

describe("parseIdentity", () => {
	it("defaults the optional fields", () => {
		const got = parseIdentity(JSON.stringify({ id: "u", username: "x", role: "guest" }));
		assert.deepEqual(got, { sid: null, user: { id: "u", username: "x", role: "guest", servers: null, serverRoles: null } });
	});

	it("rejects the wrong shapes", () => {
		for (const bad of [
			[],
			"x",
			{ username: "x", role: "guest" },
			{ id: "u", username: "x", role: "" },
			{ id: "u", username: "x", role: "guest", servers: "a" },
			{ id: "u", username: "x", role: "guest", servers: [1] },
			{ id: "u", username: "x", role: "guest", serverRoles: [] },
		]) {
			assert.equal(parseIdentity(JSON.stringify(bad)), null, JSON.stringify(bad));
		}
	});
});

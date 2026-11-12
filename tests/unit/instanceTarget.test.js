import { describe, it } from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { resolveTarget, ROOT } from "../helpers/instance.js";

// Which program the API test harness starts: the panel by default, or an external binary named by GP_TEST_BINARY.

describe("resolveTarget", () => {
	const indexJs = path.join(ROOT, "src", "server", "index.js");

	it("starts the panel with node by default", () => {
		const target = resolveTarget({});
		assert.equal(target.command, process.execPath);
		assert.deepEqual(target.args, [indexJs]);
	});

	it("treats an empty GP_TEST_BINARY as not set", () => {
		assert.deepEqual(resolveTarget({ GP_TEST_BINARY: "" }), { command: process.execPath, args: [indexJs] });
	});

	it("starts GP_TEST_BINARY with no arguments when GP_TEST_BINARY_ARGS is not given", () => {
		assert.deepEqual(resolveTarget({ GP_TEST_BINARY: "/opt/daemon/gpd" }), { command: "/opt/daemon/gpd", args: [] });
	});

	it("starts GP_TEST_BINARY with the arguments from GP_TEST_BINARY_ARGS", () => {
		const target = resolveTarget({ GP_TEST_BINARY: "gpd", GP_TEST_BINARY_ARGS: '["--config","a b.json","--verbose"]' });
		assert.equal(target.command, "gpd");
		assert.deepEqual(target.args, ["--config", "a b.json", "--verbose"]);
	});

	it("accepts an empty JSON array of arguments", () => {
		assert.deepEqual(resolveTarget({ GP_TEST_BINARY: "gpd", GP_TEST_BINARY_ARGS: "[]" }).args, []);
	});

	it("throws, naming GP_TEST_BINARY_ARGS, when the arguments are not JSON", () => {
		assert.throws(() => resolveTarget({ GP_TEST_BINARY: "gpd", GP_TEST_BINARY_ARGS: "--port 0" }), (e) => e.message.startsWith("GP_TEST_BINARY_ARGS"));
	});

	it("throws when the arguments are JSON but not an array of strings", () => {
		for (const bad of ['{"a":1}', '"--port"', "[1,2]", '["--port",null]', "null"]) {
			assert.throws(() => resolveTarget({ GP_TEST_BINARY: "gpd", GP_TEST_BINARY_ARGS: bad }), (e) => e.message.startsWith("GP_TEST_BINARY_ARGS"), bad);
		}
	});
});

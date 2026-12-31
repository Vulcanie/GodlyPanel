import path from "node:path";

// Shape check for a mods block (shared by modTemplates.js and the game packs, so neither imports the other).

export const MOD_ADAPTERS = ["folder", "workshop", "thunderstore", "script-ids"];
const LOADERS = ["forge", "fabric", "quilt", "neoforge"];
// Keys a block may carry beyond the ones the panel reads itself (adapter, label, dir, accepts, sources, loader, gameVersionFrom, note).
const EXTRA_KEYS = ["appId", "community", "framework", "flag"];
const KEYS = ["adapter", "label", "dir", "accepts", "sources", "loader", "gameVersionFrom", "note", ...EXTRA_KEYS];
const DIR_ADAPTERS = ["folder", "workshop", "thunderstore"];
const ACCEPT_EXT = /^\.[a-z0-9]{1,10}$/;
const DOTTED_PATH = /^[A-Za-z][A-Za-z0-9]*(\.[A-Za-z][A-Za-z0-9]*)+$|^[A-Za-z][A-Za-z0-9]*$/;

const isPlainObject = (v) => v !== null && typeof v === "object" && !Array.isArray(v);

// A relative path that stays inside the folder it is given. Checked for Windows forms too (drive letters, backslashes),
// because a panel that runs on Windows would follow them.
function dirProblems(dir) {
	if (!isPlainObject(dir)) return ["dir is required: { base, rel }"];
	const problems = [];
	if (dir.base !== "working" && dir.base !== "install") problems.push('dir.base must be "working" or "install"');
	const rel = dir.rel;
	if (typeof rel !== "string" || rel === "") {
		problems.push("dir.rel must be a non-empty string");
	} else if (rel.includes("\0")) {
		problems.push("dir.rel has a NUL character");
	} else if (path.win32.isAbsolute(rel) || /^[A-Za-z]:/.test(rel)) {
		problems.push("dir.rel must be relative, not absolute");
	} else if (rel.split(/[\\/]/).includes("..")) {
		problems.push("dir.rel must not go up with ..");
	}
	return problems;
}

/**
 * The problems with one mods block, as readable sentences. An empty list means the block is valid.
 * `knownSources` (the ids from services/modSources) is optional: this file can't import it, because the sources
 * import the mod service, which imports this file. Without it the sources are checked for shape only.
 */
export function validateModBlock(block, knownSources) {
	if (!isPlainObject(block)) return ["the mods block must be an object"];
	const problems = [];
	for (const key of Object.keys(block)) {
		if (!KEYS.includes(key)) problems.push(`unknown key ${key}`);
	}
	const { adapter } = block;
	if (!MOD_ADAPTERS.includes(adapter)) problems.push(`adapter must be one of ${MOD_ADAPTERS.join(", ")}`);
	if (typeof block.label !== "string" || block.label.trim() === "") problems.push("label must be a non-empty string");

	if (DIR_ADAPTERS.includes(adapter)) {
		problems.push(...dirProblems(block.dir));
	} else if (adapter === "script-ids") {
		// ARK's ids live in the start script, not a folder, so there is no dir to check.
		if (block.dir !== undefined) problems.push("script-ids takes no dir");
		if (typeof block.flag !== "string" || block.flag === "") problems.push("script-ids needs a flag");
	}

	if (block.accepts !== undefined) {
		if (!Array.isArray(block.accepts)) {
			problems.push("accepts must be an array");
		} else {
			for (const item of block.accepts) {
				if (item !== "archive" && !(typeof item === "string" && ACCEPT_EXT.test(item))) problems.push(`accepts item ${JSON.stringify(item)} must be "archive" or a file extension like ".jar"`);
			}
		}
	}

	if (block.sources !== undefined) {
		if (!Array.isArray(block.sources)) {
			problems.push("sources must be an array");
		} else {
			const known = Array.isArray(knownSources) ? new Set(knownSources) : null;
			for (const item of block.sources) {
				if (typeof item !== "string") problems.push("sources must hold strings");
				else if (known && !known.has(item)) problems.push(`sources item ${item} is not a known mod source`);
			}
			if (new Set(block.sources).size !== block.sources.length) problems.push("sources must not repeat");
		}
	}

	if (block.loader !== undefined && !LOADERS.includes(block.loader)) problems.push(`loader must be one of ${LOADERS.join(", ")}`);
	if (block.gameVersionFrom !== undefined && !(typeof block.gameVersionFrom === "string" && DOTTED_PATH.test(block.gameVersionFrom))) {
		problems.push("gameVersionFrom must be a field path like mcVersion or versions.game");
	}
	if (block.note !== undefined && typeof block.note !== "string") problems.push("note must be a string");
	for (const key of ["appId", "community", "flag"]) {
		if (block[key] !== undefined && (typeof block[key] !== "string" || block[key] === "")) problems.push(`${key} must be a non-empty string`);
	}
	if (block.framework !== undefined && (!isPlainObject(block.framework) || typeof block.framework.owner !== "string" || typeof block.framework.name !== "string")) {
		problems.push("framework must be { owner, name }");
	}
	return problems;
}


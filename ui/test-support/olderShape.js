// The game tests were written against hand-written definitions, one module per game. A pack builds nearly the same object;
// this adds the two things it names differently: the main settings file has its own builder, and launchOptions is a boolean.
import { GAME_MODULES } from "./old-app/games/modules.js";
import { getPack } from "./old-app/games/packRuntime.js";
import { packModuleFor } from "./old-app/games/packTemplate.js";

const back = (path) => path.split("/").join("\\");

export function olderShape(id) {
	const module = GAME_MODULES.find((m) => m.template.id === id) ?? packModuleFor(id);
	const pack = getPack(id);
	const all = module.template.buildExtraFiles;
	// The main settings file is the one the server entry points at, or else the only one the pack writes.
	const written = pack?.config_file ?? [];
	const main = pack?.entry?.config_path ?? (written.length === 1 ? written[0].path : undefined);
	const template = { ...module.template };
	if (main && all) {
		const layout = pack.install?.layout_root ?? "";
		const mainPath = back(!layout || main.startsWith(`${layout}/`) ? main : `${layout}/${main}`);
		template.buildConfigFile = (p) => all(p).find((f) => f.relPath === mainPath);
		template.buildExtraFiles = (p) => all(p).filter((f) => f.relPath !== mainPath);
		template.configRelPath = mainPath;
	}
	return { launchOptions: false, ...module, template };
}

/** Two values some old modules also exported, read here from the main settings file the pack writes. */
export function writtenSettings(template) {
	let content = "";
	try {
		content = template.buildConfigFile?.({ name: "Test", sessionName: "Test", installDir: "C:\\x", port: 7777, queryPort: 7779 })?.content ?? "";
	} catch {
		// A pack that needs more than this to write its file exported neither value.
	}
	const lines = content.split(/\r?\n/);
	return {
		SETTINGS_SECTION: /^\[(.+)\]$/m.exec(content.replace(/\r/g, ""))?.[1],
		SANDBOX_DEFAULTS: lines.filter((l) => /^[A-Za-z][\w]*=/.test(l)).map((l) => [l.slice(0, l.indexOf("=")), l.slice(l.indexOf("=") + 1)]),
	};
}

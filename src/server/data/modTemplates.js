import { MOD_ADAPTERS, validateModBlock } from "./modBlock.js";
import { GAME_MODULES } from "../games/modules.js";

// How each game takes mods, and what the panel can do about it.
//
//   folder       mods are files or folders dropped into a directory the game reads
//   workshop     Steam Workshop items, downloaded with SteamCMD and listed in a file
//   thunderstore Thunderstore packages, unpacked into BepInEx's plugins folder
//   script-ids   mod ids written into the start script (ARK)
//
// `dir` is where the game looks: `base` and `rel` work as in backupTemplates.js.
// `sources` lists the places a mod can be fetched from (see services/modSources), so the
// Mods tab only offers the ones a game can use. Games not listed here have no mod support in the panel.
//
// A game module can declare its own block (`mods` in games/<id>.js); collectModBlocks adds it below.
//
// Only Conan Exiles and Minecraft are checked against the real games so far.

export { MOD_ADAPTERS, validateModBlock };

/**
 * Add each game module's `mods` block to `target`, keyed by its template id. A block can't replace an entry that is already
 * there (a typo in a game's id would otherwise silently overwrite Conan's entry), and an invalid block stops the load
 * with the template id in the message.
 */
export function collectModBlocks(target, modules, knownSources) {
	for (const m of modules) {
		if (!m.mods) continue;
		const id = m.template.id;
		if (Object.hasOwn(target, id)) throw new Error(`The game ${id} declares mods, but its id already has mod support built in. Pick another template id or drop the mods block.`);
		const problems = validateModBlock(m.mods, knownSources);
		if (problems.length > 0) throw new Error(`The mods block of ${id} is invalid: ${problems.join("; ")}`);
		target[id] = m.mods;
	}
	return target;
}

export const MOD_TEMPLATES = {
	"minecraft-modpack": {
		adapter: "folder",
		label: "Mods",
		dir: { base: "working", rel: "mods" },
		accepts: [".jar"],
		sources: ["modrinth", "curseforge", "github", "url"],
		note: "Drop mod .jar files here. They must match the modpack's Minecraft and loader version.",
	},
	"7days": {
		adapter: "folder",
		label: "Mods",
		dir: { base: "working", rel: "Mods" },
		accepts: ["archive"],
		sources: ["github", "url"],
		note: "Each mod is a folder (with a ModInfo.xml) inside the Mods folder. Upload a mod's .zip.",
	},
	palworld: {
		adapter: "folder",
		label: "Mods",
		dir: { base: "working", rel: "Pal/Content/Paks/~mods" },
		accepts: [".pak"],
		sources: ["github", "url"],
		note: "Pak mods go in the ~mods folder.",
	},
	conan: {
		adapter: "workshop",
		label: "Mods",
		appId: "440900",
		dir: { base: "working", rel: "ConanSandbox/Mods" },
		accepts: [".pak"],
		sources: ["workshop", "url"],
		note: "Add a Steam Workshop item by its number, or upload a .pak. The panel keeps modlist.txt for you.",
	},
	valheim: {
		adapter: "thunderstore",
		label: "Mods (BepInEx)",
		dir: { base: "working", rel: "BepInEx/plugins" },
		accepts: [".dll", "archive"],
		sources: ["thunderstore", "github", "url"],
		community: "valheim",
		framework: { owner: "denikson", name: "BepInExPack_Valheim" },
		note: "Adds BepInEx if it isn't there, then installs mods from Thunderstore by name (Owner-Name).",
	},
	"ark-ase": { adapter: "script-ids", label: "Mods", flag: "GameModIds", sources: [], note: "Steam Workshop mod numbers, in the order they load." },
	"ark-asa": { adapter: "script-ids", label: "Mods", flag: "-mods=", sources: [], note: "CurseForge mod numbers, in the order they load." },
};

// Games added one module each (see games/index.js).
collectModBlocks(MOD_TEMPLATES, GAME_MODULES);

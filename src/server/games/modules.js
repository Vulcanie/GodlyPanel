import { packModules } from "./packTemplate.js";
import terraria from "./legacy/terraria.js";

// Every game the panel offers beyond its inline templates in data/gameTemplates.js: the game packs (games/*.toml) in id order,
// plus Terraria with tModLoader, the one game still on a JS definition (see games/UNCONVERTED.md).
export const GAME_MODULES = [...packModules(), terraria];

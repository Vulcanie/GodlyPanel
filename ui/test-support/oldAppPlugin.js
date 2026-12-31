// The tests import the old panel's files by their old paths (../../../src/server/...). This points those at test-support/old-app.
import { fileURLToPath } from "node:url";

const OLD = fileURLToPath(new URL("./old-app/", import.meta.url));
const SHAPE = fileURLToPath(new URL("./olderShape.js", import.meta.url));
const GAME = "\0old-game:";

export function oldApp() {
	return {
		name: "old-app-for-tests",
		enforce: "pre",
		resolveId(source) {
			const wanted = /^(?:\.\.\/)+src\/server\/(.+)$/.exec(source)?.[1];
			if (!wanted) return null;
			const game = /^data\/games\/([a-z0-9-]+)\.js$/.exec(wanted)?.[1];
			return game ? `${GAME}${game}` : OLD + wanted;
		},
		load(id) {
			if (!id.startsWith(GAME)) return null;
			const game = id.slice(GAME.length);
			const from = JSON.stringify(`${OLD}games/modules.js`);
			return `import { olderShape, writtenSettings } from ${JSON.stringify(SHAPE)};
const shape = olderShape(${JSON.stringify(game)});
export default shape;
export const { SETTINGS_SECTION, SANDBOX_DEFAULTS } = writtenSettings(shape.template);`;
		},
	};
}

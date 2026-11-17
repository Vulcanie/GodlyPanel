import { getConfig } from "../config/configStore.js";

/**
 * The port people reach the panel on. Behind godlyd (ADR-009) this process listens on a private port and the daemon answers on the
 * public one, which it tells us through GP_PUBLIC_PORT; that is the one a game server must not take.
 */
export function panelPort() {
	return Number(process.env.GP_PUBLIC_PORT) || Number(process.env.GHP_PORT) || getConfig().http.port;
}

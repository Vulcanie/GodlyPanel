import { internalCall } from "./opsClient.js";

// Node's side of notifications and Discord when `godlyd` owns them (GP_INTEGRATIONS_OWNER=rust, ADR-015). The daemon posts the
// webhooks, sends the mail, runs the audit feed and the Discord bot; Node keeps the desktop notification (it is a message to the
// Electron parent) and forwards the events only Node writes (sign-ins, admin actions). This file is the only place that speaks
// `/internal/integrations`.

/** The flag, read on every call so a test can change it. It needs GP_OPS_OWNER=rust as well (godlyd refuses to start otherwise). */
export const integrationsRustOwned = () => process.env.GP_INTEGRATIONS_OWNER === "rust";

const quiet = (promise) => promise.catch((err) => console.warn(`[integrations] The daemon didn't take that: ${err.message}`));

export const integrations = {
	/** An event Node wrote. The daemon decides whether it is posted anywhere. Never throws, never waits for the post. */
	event: (event) => quiet(internalCall("POST", "/internal/integrations/event", event)),
	/** Settings or secrets changed: the daemon re-reads them and starts, stops or restarts the bot. */
	apply: () => quiet(internalCall("POST", "/internal/integrations/apply", {})),
	/** What the bot is doing now, for Settings. */
	botState: async () => {
		try {
			return await internalCall("GET", "/internal/integrations/bot");
		} catch (err) {
			return { status: "error", detail: `The panel daemon isn't answering: ${err.message}`, user: null, registered: false };
		}
	},
	/** A message for the update channel (Node's own update flow). Never throws, never waits for the post. */
	updateAlert: (message) => quiet(internalCall("POST", "/internal/integrations/update-alert", { message: String(message) })),
	/** A real test through the daemon's channels; the result is each channel's outcome. */
	test: () => internalCall("POST", "/internal/integrations/test", {}, 30_000),
};

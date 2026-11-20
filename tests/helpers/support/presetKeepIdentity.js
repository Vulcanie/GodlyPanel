// Copied from the Node server before it was deleted (S9); test fixtures only.
// Settings that say who a server is, not how it plays.
const IDENTITY_KEYS = [
	"ServerName",
	"SessionName",
	"ServerPassword",
	"AdminPassword",
	"ServerAdminPassword",
	"RconPassword",
	"RCONPassword",
	"RconPort",
	"RCONPort",
	"ServerPort",
	"PublicPort",
	"PublicIP",
	"QueryPort",
	"Port",
	"server-port",
	"query.port",
	"rcon.port",
	"rcon.password",
	"motd",
	"level-name",
];

const escape = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const keyPattern = (key) => new RegExp(`(?<![A-Za-z0-9_.-])(${escape(key)})(\\s*=\\s*)("[^"\\r\\n]*"|[^\\r\\n,)]*)`, "i");

/**
 * Put the target's own values for identity settings into the preset's text.
 * Handles `Key=value` lines and values inside a struct (`Key="value",`); files in
 * other formats (JSON, XML) are applied as they are.
 */
export function keepIdentity(presetText, currentText) {
	let out = presetText;
	for (const key of IDENTITY_KEYS) {
		const mine = keyPattern(key).exec(currentText);
		if (!mine) continue;
		const re = new RegExp(keyPattern(key).source, "gi");
		out = out.replace(re, (whole, k, eq) => `${k}${eq}${mine[3]}`);
	}
	return out;
}

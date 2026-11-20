// Copied from the Node server before it was deleted (S9); test fixtures only.
// ModError is reduced to the message/code/status shape the test reads; the production class lives in the Rust port now.

export class ModError extends Error {
	constructor(message, code = "mod_error", status = 400, details = undefined) {
		super(message);
		this.code = code;
		this.status = status;
		if (details !== undefined) this.details = details;
	}
}

const PACKAGE_REF = /^([A-Za-z0-9_]+)-([A-Za-z0-9_]+)(?:-(\d+\.\d+\.\d+))?$/;

export function parseThunderstoreRef(text) {
	const s = String(text ?? "").trim();
	const url = /thunderstore\.io\/c\/[^/]+\/p\/([A-Za-z0-9_]+)\/([A-Za-z0-9_]+)/i.exec(s);
	if (url) return { owner: url[1], name: url[2], version: null };
	const ref = PACKAGE_REF.exec(s);
	if (ref) return { owner: ref[1], name: ref[2], version: ref[3] ?? null };
	throw new ModError('Use a package name like "Owner-Name" (optionally "-1.2.3"), or its Thunderstore page address.', "bad_package");
}

// Install smoke for a running panel (S5 exit: the 5-game install on a clean Windows and a clean Linux machine).
//
//   node scripts/smoke-install.mjs --url http://127.0.0.1:8765 --user admin --password <pw> [--games valheim,palworld,...] [--minutes 45]
//
// For each game it asks the panel for suggested settings (free ports), creates a server from them, follows the creation job to its end
// and checks the server then appears in the server list. It prints one line per game and exits 1 if any game did not install.
// Run it against a fresh install of the panel (the one under test: GP_CONTENT_OWNER=rust, or the Node owner for a comparison) and keep
// the output with the stage notes. Games that need a download agreed to first (SteamCMD, a zip release) answer 409; agree once in the
// panel's own creation form, then run this again.
//
// Not run from the build machine: it downloads each game's files through Steam, which is the point.

const arg = (name, fallback) => {
	const i = process.argv.indexOf(`--${name}`);
	return i > 0 ? process.argv[i + 1] : fallback;
};
const base = (arg("url", "http://127.0.0.1:8765")).replace(/\/$/, "");
const user = arg("user");
const password = arg("password");
const games = arg("games", "valheim,palworld,7days,zomboid,rust").split(",").map((g) => g.trim()).filter(Boolean);
const limitMs = Number(arg("minutes", 45)) * 60_000;
if (!user || !password) {
	console.error("Usage: node scripts/smoke-install.mjs --url <panel url> --user <name> --password <pw> [--games a,b,c] [--minutes 45]");
	process.exit(2);
}

let cookie = "";
async function call(method, path, body) {
	const res = await fetch(base + path, {
		method,
		headers: { ...(body ? { "Content-Type": "application/json" } : {}), ...(cookie ? { Cookie: cookie } : {}) },
		body: body ? JSON.stringify(body) : undefined,
	});
	const set = res.headers.get("set-cookie");
	if (set && path === "/api/auth/login") cookie = set.split(";")[0];
	let json = null;
	try {
		json = await res.json();
	} catch {
		// no body
	}
	return { status: res.status, json };
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const login = await call("POST", "/api/auth/login", { username: user, password });
if (login.status !== 200 || !cookie) {
	console.error(`Could not sign in (${login.status}).`);
	process.exit(2);
}

const results = [];
for (const game of games) {
	const started = Date.now();
	const name = `Smoke ${game} ${started.toString(36)}`;
	let verdict;
	try {
		const suggested = await call("GET", `/api/templates/${encodeURIComponent(game)}/suggest`);
		if (suggested.status !== 200) throw new Error(`no such game here (${suggested.status}: ${suggested.json?.error ?? "?"})`);
		// The suggestion holds the free ports; the text fields a game asks for (a session name, a password) get plain test values.
		const listing = (await call("GET", "/api/templates")).json?.find?.((t) => t.id === game);
		const fields = Object.fromEntries((listing?.fields ?? []).map((f) => [typeof f === "string" ? f : f.key, /password/i.test(typeof f === "string" ? f : f.key) ? "smoke-pass-1234" : "Smoke test"]));
		const made = await call("POST", "/api/servers", { ...fields, ...suggested.json.ports, templateId: game, name });
		if (made.status === 409) throw new Error(`needs a download agreed to first (${made.json?.code}); agree once in the panel's form`);
		if (made.status !== 200) throw new Error(`creation refused (${made.status}: ${made.json?.error ?? "?"})`);
		let job;
		while (Date.now() - started < limitMs) {
			await sleep(5000);
			job = (await call("GET", `/api/servers/create/${encodeURIComponent(made.json.jobId)}`)).json;
			if (job?.status === "done" || job?.status === "error") break;
		}
		if (job?.status !== "done") throw new Error(job?.status === "error" ? job.error : `not finished after ${Math.round(limitMs / 60000)} min (last: ${job?.status})`);
		const list = await call("GET", "/api/status");
		if (!list.json || !(name in list.json)) throw new Error("the job finished but the server is not in the list");
		verdict = { game, ok: true, seconds: Math.round((Date.now() - started) / 1000) };
	} catch (e) {
		verdict = { game, ok: false, why: e.message, seconds: Math.round((Date.now() - started) / 1000) };
	}
	results.push(verdict);
	console.log(verdict.ok ? `ok    ${game}  ${verdict.seconds}s` : `FAIL  ${game}  ${verdict.why}`);
}
const failed = results.filter((r) => !r.ok).length;
console.log(`\n${results.length - failed} of ${results.length} installed.`);
process.exit(failed ? 1 : 0);

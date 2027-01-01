// Lists the unit and API test files, one per line, for CI to hand to `node --test`.
//
//   node scripts/test-files.mjs          every file (what the Windows machines run)
//   node scripts/test-files.mjs linux    the files that also pass on Linux
//
// The panel is a compiled program that behaves as the system it was built for. The stand-ins for Windows programs
// (tests/helpers/winshim) fool the tests' own side but not the panel, so the files that need it to act as on Windows
// (start a server from its .bat, open the firewall, update itself) run only on Windows. A file not listed below runs
// on both.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const WINDOWS_ONLY = `
	autostart backupMinecraft backupSkip backups creation discordBot exportBundle files filesDaemon foreignProcess golden handover hang lifecycle manage metrics minecraftOps modpackCreate mods network playerAdmin ports rconRotation recovery recoveryLoop recoveryOff removal schedules selfUpdate servers sharedSaves signedUpdates updateSafety visibility
`
	.trim()
	.split(/\s+/)
	.map((name) => `tests/api/${name}.test.js`);

export function testFiles(kind = "all") {
	const files = ["unit", "api"].flatMap((dir) =>
		fs
			.readdirSync(path.join(root, "tests", dir))
			.filter((f) => f.endsWith(".test.js"))
			.sort()
			.map((f) => path.posix.join("tests", dir, f)),
	);
	if (kind === "all") return files;
	if (kind !== "linux") throw new Error(`Unknown kind "${kind}" (all or linux).`);
	const gone = WINDOWS_ONLY.filter((f) => !files.includes(f));
	if (gone.length) throw new Error(`Listed as Windows-only but not there: ${gone.join(", ")}`);
	return files.filter((f) => !WINDOWS_ONLY.includes(f));
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
	console.log(testFiles(process.argv[2]).join("\n"));
}

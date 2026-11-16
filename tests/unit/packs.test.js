import assert from "node:assert/strict";
import test from "node:test";
import { buildConfigFiles, buildInstallSteps, buildLaunch, buildWarnings, parsePack, resolveValues } from "../../src/server/games/packs.js";

const HEAD = `schema = 1
[game]
id = "t"
name = "T"
type = "t"
method = "process"
`;
const pack = (body) => parsePack(HEAD + body);
const values = (p, raw = {}) => resolveValues(p, raw);

test("replace rewrites characters instead of rejecting", () => {
	const p = pack(`
[[field]]
key = "n"
label = "N"
type = "text"
replace = { pattern = "[ ]", with = "_" }
[launch]
exe = "x"
args = ["{n}"]`);
	assert.deepEqual(buildLaunch(p, values(p, { n: "a b c" })).args, ["a_b_c"]);
});

test("generate fills an empty value with a random token, keeps a given one", () => {
	const p = pack(`
[[field]]
key = "pw"
label = "P"
type = "password"
generate = 20
[launch]
exe = "x"
args = ["{pw}"]`);
	const a = values(p).pw;
	assert.match(a, /^[A-Za-z0-9]{20}$/);
	assert.notEqual(a, values(p).pw);
	assert.equal(values(p, { pw: "mine" }).pw, "mine");
});

test("AND conditions: every when key set, every unless key unset", () => {
	const p = pack(`
[[field]]
key = "a"
label = "A"
type = "text"
[[field]]
key = "b"
label = "B"
type = "text"
[launch]
exe = "x"
args = [{ when = ["a", "b"], arg = "both" }, { when = "a", unless = "b", arg = "onlya" }]`);
	assert.deepEqual(buildLaunch(p, values(p, { a: "1", b: "1" })).args, ["both"]);
	assert.deepEqual(buildLaunch(p, values(p, { a: "1" })).args, ["onlya"]);
	assert.deepEqual(buildLaunch(p, values(p, {})).args, []);
});

test("compose builds one value from a conditional template", () => {
	const p = pack(`
[[field]]
key = "a"
label = "A"
type = "text"
[[compose]]
key = "tail"
when = "a"
text = "-x={a}"
[launch]
exe = "x"
args = ["base{tail}"]`);
	assert.deepEqual(buildLaunch(p, values(p, { a: "1" })).args, ["base-x=1"]);
	assert.deepEqual(buildLaunch(p, values(p, {})).args, ["base"]);
});

test("json and xml filters escape values", () => {
	const p = pack(`
[[field]]
key = "n"
label = "N"
type = "text"
[[config_file]]
path = "a.json"
kind = "lines"
lines = ['{{"n": "{n|json}"}}', "<n>{n|xml}</n>"]
final_newline = false
eol = "lf"
[launch]
exe = "x"`);
	const [f] = buildConfigFiles(p, values(p, { n: 'a"b<c' }));
	assert.equal(f.content, '{"n": "a\\"b<c"}\n<n>a&quot;b&lt;c</n>');
});

test("ids field accepts numbers and workshop links, de-duplicates, rejects junk", () => {
	const p = pack(`
[[field]]
key = "mods"
label = "M"
type = "ids"
max_items = 3
[[config_file]]
path = "m.txt"
kind = "lines"
lines = [{ each = "mods", text = "mod {item}" }, { each = "mods", sep = ";", text = "{item}" }]
[launch]
exe = "x"`);
	const v = values(p, { mods: "12, https://steamcommunity.com/sharedfiles/filedetails/?id=34 12 56" });
	assert.equal(v.mods, "12,34,56");
	assert.equal(buildConfigFiles(p, v)[0].content, "mod 12\r\nmod 34\r\nmod 56\r\n12;34;56\r\n");
	assert.throws(() => values(p, { mods: "abc" }), /not a Workshop id/);
	assert.throws(() => values(p, { mods: "1 2 3 4" }), /at most 3/);
});

test("config_file honours when/unless and rejects bad references", () => {
	const p = pack(`
[[field]]
key = "a"
label = "A"
type = "bool"
[[config_file]]
path = "x.txt"
kind = "lines"
lines = ["x"]
when = "a"
[launch]
exe = "x"`);
	assert.equal(buildConfigFiles(p, values(p, { a: true })).length, 1);
	assert.equal(buildConfigFiles(p, values(p, {})).length, 0);
	assert.throws(() => pack(`
[[config_file]]
path = "x.txt"
kind = "lines"
lines = ["{nope}"]
[launch]
exe = "x"`), /nope/);
	assert.throws(() => pack(`
[[config_file]]
path = "x.txt"
kind = "lines"
lines = ["{n|bogus}"]
[launch]
exe = "x"`), /bogus|n/);
});

test("a stray brace is rejected, doubled braces are literal", () => {
	assert.throws(() => pack(`
[launch]
exe = "x"
args = ['a{b']`), /unclosed/);
	const p = pack(`
[launch]
exe = "x"
args = ['{{"a": 1}}']`);
	assert.deepEqual(buildLaunch(p, values(p)).args, ['{"a": 1}']);
});

test("install steps, metadata and warnings validate", () => {
	const p = pack(`
[game.x]
[install]
branch = "evrima"
estimated_bytes = 100
[[field]]
key = "a"
label = "A"
type = "text"
[[warning]]
when = "a"
text = "hi {a}"
[[install_step]]
type = "copy_if_missing"
from = "d/a.ini"
to = "b/a.ini"
[launch]
exe = "x"`.replace("[game.x]\n", ""));
	assert.deepEqual(buildWarnings(p, values(p, { a: "z" })), ["hi z"]);
	assert.deepEqual(buildWarnings(p, values(p, {})), []);
	assert.throws(() => pack(`
[[install_step]]
type = "copy_if_missing"
from = "../x"
[launch]
exe = "x"`), /to is required|\.\./);
	assert.throws(() => pack(`
[[install_step]]
type = "nope"
[launch]
exe = "x"`), /type must be one of/);
});

test("config_file path may be a template; an escaping value is refused", () => {
	const p = pack(`
[[field]]
key = "g"
label = "G"
type = "text"
default = "x"
[[config_file]]
path = "galaxy/{g}/m.lua"
kind = "lines"
lines = ["a"]
[launch]
exe = "x"`);
	assert.equal(buildConfigFiles(p, values(p, { g: "Sol" }))[0].path, "galaxy/Sol/m.lua");
	assert.throws(() => buildConfigFiles(p, values(p, { g: ".." })), /must not contain/);
	assert.throws(() => pack(`
[[config_file]]
path = "../{g}/m.lua"
kind = "lines"
lines = ["a"]
[launch]
exe = "x"`), /\.\./);
});

test("clean_default cleans and cuts the default_from fallback", () => {
	const p = pack(`
[[field]]
key = "s"
label = "S"
type = "text"
default_from = "name"
clean_default = true
strip = '[;]'
replace = { pattern = " ", with = "_" }
max_len = 6
[launch]
exe = "x"
args = ["{s}"]`);
	assert.equal(values(p, { name: " ab ; cd efgh" }).s, "ab_cd_");
	assert.equal(values(p, { s: "typed", name: "zz" }).s, "typed");
});

test("workshop_download validates and resolves its ids", () => {
	const base = `
[[field]]
key = "mods"
label = "Mods"
type = "ids"
[launch]
exe = "x"
[[install_step]]
type = "workshop_download"
app_id = "550"
ids = "mods"
to = "addons"
layout = "vpk"
when = "mods"
`;
	const p = pack(base);
	const [step] = buildInstallSteps(p, values(p, { mods: "12, 34" }));
	assert.deepEqual(step, { type: "workshop_download", app_id: "550", ids: "12,34", to: "addons", layout: "vpk", expect: [], note: "" });
	assert.deepEqual(buildInstallSteps(p, values(p, {})), []);
	assert.throws(() => pack(base.replace('layout = "vpk"', 'layout = "zip"')), /layout/);
	assert.throws(() => pack(base.replace('app_id = "550"', 'app_id = "x"')), /app_id/);
	assert.throws(() => pack(base.replace('ids = "mods"', 'ids = "nope"')), /ids must name a field of type ids/);
	assert.throws(() => pack(base + 'expect = ["a/b"]\n'), /expect/);
});

test("line_set validates and fills its templates", () => {
	const base = `
[[field]]
key = "n"
label = "N"
type = "text"
[launch]
exe = "x"
[[install_step]]
type = "line_set"
path = "cfg/Server.cfg"
set = { ServerName = '"{n}"', MaxPlayers = "5" }
create = ["// hi", 'ServerName="{n}"']
`;
	const p = pack(base);
	const [step] = buildInstallSteps(p, values(p, { n: "Mine" }));
	assert.deepEqual(step, { type: "line_set", path: "cfg/Server.cfg", set: { ServerName: '"Mine"', MaxPlayers: "5" }, create: ["// hi", 'ServerName="Mine"'] });
	assert.throws(() => pack(base.replace("MaxPlayers", "\"Max Players\"")), /plain key name/);
	assert.throws(() => pack(base.replace("create = [", "create = 5 #[")), /create must be a list/);
	assert.throws(() => pack(base.replace("cfg/Server.cfg", "../Server.cfg")), /\.\./);
	assert.throws(() => pack(base.replace('"{n}"\', MaxPlayers', '"{zz}"\', MaxPlayers')), /zz|unknown/i);
});

test("[entry], [mods], hidden and description validate", () => {
	const base = `schema = 1
[game]
id = "x"
name = "X"
type = "x"
method = "steamcmd"
hidden = true
description = "One line."
[[field]]
key = "n"
label = "N"
type = "text"
[launch]
cwd = "."
exe = "x"
[entry]
start_script = "Start_X.bat"
config_path = "cfg/{n}.ini"
session_name = "{n}"
query_port = true
[entry.config_paths]
main = "cfg/a.ini"
[entry.extra]
beaconPort = "{n}"
[mods]
adapter = "folder"
label = "Mods"
dir = { base = "working", rel = "mods" }
`;
	const pk = parsePack;
	const p = pk(base);
	assert.equal(p.game.hidden, true);
	assert.equal(p.entry.start_script, "Start_X.bat");
	assert.throws(() => pk(base.replace("Start_X.bat", "a/b.bat")), /start_script/);
	assert.throws(() => pk(base.replace("cfg/a.ini", "../a.ini")), /\.\./);
	assert.throws(() => pk(base.replace("beaconPort", "port")), /extra|reserved/i);
	assert.throws(() => pk(base.replace('"{n}"\n[mods]', '"{zz}"\n[mods]')), /zz|unknown/i);
	assert.throws(() => pk(base.replace("query_port = true", "query_port = 1")), /query_port/);
	assert.throws(() => pk(base.replace("[entry.extra]", "[entry.extra]\nbogus_key = 'x'\n[entry.nope]\nz = 1")), /entry/);
	assert.throws(() => pk(base.replace('adapter = "folder"', 'adapter = "nope"')), /adapter/);
	assert.throws(() => pk(base.replace("hidden = true", 'hidden = "yes"')), /hidden/);
});

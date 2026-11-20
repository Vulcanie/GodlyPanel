# Security

GodlyPanel controls processes and files on the computer it runs on, so security
reports are taken seriously, and are wanted.

## Reporting a problem

Please **don't open a public issue** for something exploitable. Use GitHub's
private reporting instead: on the repository page choose **Security → Report a
vulnerability**. Include what you found, how to reproduce it, and which version.

This is a one-person project, so replies are best-effort rather than on a schedule,
but a report with clear steps to reproduce is looked at promptly.

## What the panel is designed to defend against

It is a tool for a trusted home or community network, not the open internet. It
assumes:

- the computer running it is yours, and whoever has an **admin** account is trusted
  to run programs on it (an admin can already do that by editing a server's start
  script, so the panel doesn't pretend otherwise);
- **moderators** are trusted to run servers (start, stop, update, back up, read logs, use the console,
  kick and ban) but not to see passwords, change settings or delete anything;
- people with a **custom role** are trusted with exactly the permissions the role lists and no more (see below);
- **guests** (called Viewers in the interface) are not trusted, and can only see server status;
- the network is not hostile.

Against that model it does the following:

- accepts connections only from local-network addresses, and answers to an IP
  address, `localhost` or the computer's own name, which blocks DNS-rebinding
  attacks from web pages;
- has server-enforced roles on every route, with sessions revoked immediately when
  a role or password changes;
- hashes passwords with bcrypt, rate-limits sign-in per account and per address,
  and takes the same time to answer for unknown and known usernames;
- keeps sessions in HttpOnly, SameSite=Strict cookies, and rejects unsigned tokens; each sign-in is also a
  record the panel keeps (when, from where, on what), so a person can see theirs and end any of them, an
  administrator can end anyone's, and signing out really ends it rather than only forgetting the cookie;
- keeps file access, config editing and uploads within the server folders it
  manages, identifies uploaded images by their bytes, and never puts a command
  from a config file through a shell;
- records who did what (sign-ins, failed sign-ins, every change, and what a role refused) in the activity
  log, without request bodies, passwords or the values of settings; an administrator can export it, and an
  audit webhook can post each entry to a channel outside this PC as it happens;
- keeps API keys and webhooks in a separate file from ordinary settings, so a
  settings file is safe to paste into a support thread, and keeps that file in a hidden,
  private folder outside the data folder, so copying or backing up `data` doesn't copy it.

### The newer surfaces

- **Custom roles and console limits.** A role is a list of permissions from a fixed catalog, kept in `roles.json`, with the three
  built-in roles locked in code (and `admin` always meaning everything). Every route checks the permission on the server, and
  the per-server role of the signed-in person (`serverRoles`) is the one used, never one the request names. An `admin` entry is never
  accepted as a per-server role, so no one can be made an administrator of a single server. The permissions that matter most are not in
  the catalog at all, so no role can hold them: reading passwords and config files, changing a server's settings, restoring or
  deleting a backup, deleting or cloning a server, installing mods, creating servers, managing people and changing the panel's
  settings are administrator-only. A person with `roles.manage` can only grant what they hold themselves, can't change a role's
  console limits, and can't assign a role to anyone (assigning is administrator-only). A role in use can't be deleted. Permissions are looked up on every request, so a change to a role applies at once,
  and giving a person a different role ends their sessions. A role's console limit ("allow" or "deny" a list of first words, with `*` wildcards) is applied by one
  function before anything reaches a game's console; with a limit set, a command with line breaks, other control characters, `;`, `|` or `&&`,
  or an odd leading `/`, is refused outright, and a missing user or unknown role is refused. The matcher walks the strings itself, with no
  regular expression built from a pattern, so no pattern can make it slow. A deny-list can only name commands someone thought of, so an
  allow-list is the stronger choice.
- **The file manager.** Every path the browser sends goes through one resolver that joins it onto the server's own folder only after
  it passes strict rules: no `..`, drive letters, alternate data streams, reserved device names, over-long names, or a link/junction
  anywhere along the path (each part is checked with `lstat`), and a server whose folder holds the panel's own data can't be
  browsed. The panel's own files (the trash, its settings file, `.bak` copies) can be read but not changed. Reading and saving are
  limited to text up to 2 MB; uploads to 100 MB. Only an administrator may save, upload or rename to a launcher or program type
  (`.bat`, `.cmd`, `.ps1`, `.exe`, `.dll`, `.js` and similar, with trailing dots and spaces ignored as Windows does) or unpack a zip.
  Unpacking refuses any entry that would escape the folder and replaces nothing. Deleting moves to a per-server trash that can be
  restored. Failures report only the panel's own plain message, never an absolute path.
- **Mod downloads.** Every mod address, and every redirect it follows, goes through one guard: https only, no embedded username or
  password, the default port, a host the provider named (or one the person chose to trust), and a name that resolves only to public
  addresses, so a mod link can't be used to reach something inside your network. Each file is checked against its source's
  checksum, a dependency tree and file count are capped, a mod's archive is checked for entries that escape the folder, and a failed
  install takes back what that call installed. Mod updates stage the old files outside the game's folders and put them back if the
  new install fails. The panel's record of what it installed (`modlocks`) lives in its own data folder, named by a hash of the server's
  name, never beside the game's files.
- **The player mod pack.** The pack link on the community address carries a secret token, can be turned off or replaced, and every
  failure answers with the same plain 404 so a link can't be used to find out which servers exist or share. It is limited per visitor, builds at most a
  couple of zips at once, and ships only recorded, unchanged files for mods meant for players (a CurseForge mod is named, never copied).
  It is mounted on the community listener only, never on the panel's own port, and no sign-in is involved, so **anyone holding the
  link can download the pack**.
- **Exporting and importing a server.** A `.gpserver` file never holds a path from the exporting PC (paths are tokens the importer
  fills in) and, unless asked, no passwords. The export is of a stopped server only, and the file can be downloaded once. An imported
  file is treated as hostile: it must be a readable archive; every name in it is checked before anything is extracted (no links, special files or
  escaping paths); the manifest is size-limited and validated, and one made by a newer panel is refused; the server is rebuilt in a new folder
  the import creates itself; settings that point outside it are refused; and any failure removes everything the import made without touching a
  folder that was already there. What the panel can't judge is the start script inside, which will run on the importing PC: only import files
  you trust. An uploaded bundle is held under a random id (never a path) and old ones are swept.
- **Safer game updates.** A backup of the save folders can be taken between stopping a server and updating it (and the update is not run if it
  fails); the panel then watches for the server to report online, and records the outcome. A roll-back restores the saves from that backup (never the
  game's files), with its own safety backup, only for the newest update, once, and only on a stopped server.
- **Downloads other than from Steam.** A game installed from its maker's website or GitHub (Minecraft, Terraria, tModLoader) is fetched only after
  the person agrees in a dialog that shows the address, size and checksum; only over https from a fixed list of hosts (a redirect off the list is
  refused), within a size limit, and installed only if the published SHA-1/SHA-256 matches (tModLoader requires GitHub to publish one); the
  archive's names are checked before unpacking. Terraria's XNA Framework files come from a fixed Microsoft address with a fixed size and checksum
  and a valid Authenticode signature, and are unpacked (an administrative image), never installed.
- **Smaller backups.** Backups can be written as zip, `.tar.zst` or `.tar.xz` through Windows' own `tar.exe` (never another `tar` found on the
  `PATH`), with fixed option strings built from three level names, so a setting can't inject an argument. Every backup is read back before it is
  kept, an older backup is replaced only after its rewrite verifies, and old zips keep working unchanged.
- **Translations.** The interface's words are plain data (`ui/src/locales/*.json`) checked in CI for matching placeholders and the only markup
  the panel renders (`<b>`, `<i>`, `<code>`), so a translation can't add a script or a link.

- **Off-machine backups.** The secret key of an S3-compatible destination is kept in
  `secrets.json`, never in `config.json` or in anything the interface can read back (it only
  ever learns that a key is set). A folder destination can't be inside the local backup folder.
  Use a key limited to one bucket; the panel only ever lists, uploads, downloads and deletes
  objects under its own server folders in it.
- **Kicking and banning.** Names and ids typed into the panel are checked against what the game
  accepts and refused if they could end a console command and start another (line breaks,
  quotes, semicolons). Every action is in the activity log with who did it. Kick needs the
  moderator role or above; ban and list changes the same.
- **The Discord bot.** It uses the bot token from `secrets.json` and answers only in the Discord
  server it was set up for, never in private messages, and never mentions anyone. Looking at
  servers is open to everyone in that Discord server; starting, stopping, restarting, backing
  up and broadcasting need the admin role chosen in Settings. With no role chosen nothing can be
  changed from Discord. Being a Discord administrator is not enough on its own.
- **Windows Firewall.** The panel only reads the rule list. Adding a rule is an explicit button
  press by an administrator, builds the command from validated port numbers and a name stripped
  to plain characters, and runs it through Windows' own permission prompt on the PC.
- **Server tags** are plain labels (letters, numbers, spaces, dots, dashes, underscores).
- **The community code and the community view.** The code only ever makes *guest* accounts,
  can be switched off, replaced, set to expire and capped, and wrong guesses are slowed down
  for everyone. The community view is the one part meant to be reachable from the internet, so
  it is a separate, small web server on `127.0.0.1` (published only by a Cloudflare Tunnel the
  panel starts) rather than the panel: it answers only to its public name; serves the page,
  guest sign-in and sign-up, and the read-only status a guest sees; refuses administrator and
  moderator sign-ins unless the owner has switched on staff sign-in (below). A wrong password, an
  unknown name and a suspended account all read the same, and only the *right* password for a staff
  account is told why it can't sign in there, so the page reveals nothing a guesser didn't already
  have. Their sessions are otherwise ignored. It has no route that starts, stops, edits, deletes or reads settings; caps live
  streams and requests per visitor (using Cloudflare's reported address); and marks its cookie
  Secure. The panel itself refuses any request that carries Cloudflare's headers, so a tunnel
  pointed at it by mistake still can't reach it. The tunnel token is kept in `secrets.json`
  and handed to cloudflared through its environment, not its command line. cloudflared is
  downloaded only on request, from Cloudflare's GitHub release, and checked against the
  checksum GitHub publishes. Cloudflare can see the traffic that passes through its tunnel.

### Staff sign-in from outside (optional, off by default)

Administrators and moderators can normally sign in only on the local network. A switch under
Settings → Community view lets them sign in at the community address too, for people who are never at
home. It is **off** until an administrator turns it on (with a confirmation), and turning it on puts the
sign-in for accounts that can control the PC in front of the internet, so it is documented as a risk the owner
accepts. When it is on:

- the community listener hands signed-in staff the panel's own route table, with the same per-route role
  and per-server checks, so a moderator is still a moderator; first-run setup and sign-in are not part of
  it, and the request body limit rises to the panel's own only for a signed-in staff member;
- staff sign-in has its own, stricter, wrong-guess counter (5 per account, 12 per address, ten
  minutes), kept apart from the panel's, so guessing from the internet cannot lock an administrator out at home;
- every staff sign-in from outside is recorded in the activity log with the visitor's address, and so is switching
  the setting on or off;
- switching it off ends staff sessions' live streams at once, and their cookies stop working immediately.

The safer way to give trusted people remote access is still a mesh VPN, which opens nothing.

- **Limited moderators see only their servers.** A moderator restricted to some servers is filtered on every server-scoped route and on the live
  stream: activity and backup-progress events about other servers are not sent to them, and a log search can't be used to test guesses at a
  password that masking hides.
- **The legacy import runs a file you point it at.** Importing from the old `servers.js` loads that file as code. It is an administrator action
  (an administrator can already run programs on the PC), so only import files you trust.

### Hardening applied to the panel and the desktop app

- **Browser-side limits.** Every page is sent with a Content-Security-Policy (own-origin scripts only, no framing, no
  plugins), `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy` and a Permissions-Policy that turns
  off camera, microphone, location and the like. A browser test checks the real interface loads under it and that an
  injected script does not run.
- **Same-origin changes only.** A request that changes something is refused if the browser says it was started by
  another site, or by a page on another *port* of the same PC (which `SameSite=Strict` alone does not stop, since
  "same site" ignores the port), using the browser's own `Sec-Fetch-Site` label, with a comparison of `Origin` and
  `Host` for browsers that lack it.
- **The data folder is private.** `data` holds the password hashes, the key that signs sessions, RCON
  passwords and the Discord, cloud-storage and tunnel secrets. A folder made under the root of a drive inherits
  permissions that let every account on the PC read it and any signed-in account change it, so the panel limits `data`
  (and everything in it, including files made later) to the account running the panel, SYSTEM and Administrators,
  using well-known SIDs so it works in any Windows language. If it can't change permissions it carries on and logs why.
- **A file it can't open is not an empty file.** If the account, secrets, server or settings file exists but can't
  be read, the panel stops with a clear message instead of starting as if new and later overwriting it.
- **Passwords.** 8 to 72 bytes (bcrypt only uses the first 72, so longer would be silently cut), not one of the most
  common passwords, and not the username. Anyone can change their own password (the current one is asked for), and an
  administrator can set another person's; either ends that person's other sessions.
- **The desktop window.** No Node access in pages, a sandboxed and context-isolated renderer, web views blocked, every
  browser permission refused, the developer tools off in the packaged app (`GP_DEVTOOLS=1` turns them on for support),
  navigation away from the panel's own origin (compared by origin, not by the start of the address) and any redirect
  handed to the real browser, and only `http`/`https` links ever passed to the system.
- **Honest firewall check.** The check for whether a server's ports are open reads Windows Firewall through its COM
  interface, which any account can read. An earlier version used cmdlets that refuse a bulk read for a non-administrator
  and swallowed the error, which made every rule look as if it covered every port. Rules tied to one network adapter, one
  kind of connection or one local address (Tailscale adds an "allow everything" rule for its own address) are not counted
  as opening a game's ports.
- **Readable refusals.** A browser that is turned away (not on the network, a wrong host name, or arriving through a
  tunnel) gets a page that says why and what to do, while the app and scripts still get JSON.

### Updating

**Update now** (see [Updating GodlyPanel](docs/UPDATING.md)) makes the panel replace its own program files, so it is
held to the following.

- **Administrators only, and not from outside.** The button is an admin action, and it is refused when the request came
  through the public address (the community view), so a stolen or phished staff session from the internet can't change
  what the panel runs.
- **Only GitHub, only the release's own files.** The panel fetches an update from GitHub over HTTPS, by the file names the
  release's `update-manifest.json` gives, and follows no redirect off GitHub's download hosts. It only ever moves to a
  *newer* version.
- **Signed by the project.** The release's `update-manifest.json` has to carry an Ed25519 signature (`update-manifest.json.sig`)
  that verifies against a public key built into the app (`rust/crates/gp-update/src/manifest.rs`, mirrored in `scripts/lib/updateKey.mjs`). The private key is only a secret of the
  release workflow, never in the repository, so editing a release on GitHub, or publishing one without the key, produces
  something the app refuses. An unsigned release is never installed by itself, and neither is one whose only checksum is in
  its release notes.
- **Checked twice before anything is replaced.** The download must match the SHA-256 in that signed manifest (and its size),
  and, once unpacked, every file must match the list inside the archive. A release that publishes no checksum is never
  installed by itself. An archive with an entry outside its own folder, a link, or (for the small update) anything but
  the app's own files is refused.
- **The desktop app checks again.** The desktop shell (or `godlyd` itself, when it runs without a window) that does the hand-over re-validates the request: the unpacked
  files must be inside the panel's own updates folder, and the script that swaps them is the copy shipped inside the
  app, run from a temporary copy so replacing the app can't change it mid-run.
- **Nothing is replaced in the middle of other work,** and the swap is made by renaming, so each step is instant and can be
  undone. The new version has to report that it is running; if it doesn't, the old files are put back and the old version
  is started again.
- **Game servers and the `data` folder are never touched.**

What this does not do: **it can't protect you from someone who holds the project's signing key,** which is also what the
release workflow signs with, so a compromise of the workflow's secrets (or of the maintainer's PC, where the key was made)
would let a malicious update through. It also can't help a copy installed before signing began: the first signed release
has to be installed by an app that has the key, so that update, and any made by hand, rest on the checksum and on
where you downloaded it. The program isn't Windows code-signed yet ([plan](docs/CODE_SIGNING.md)), so Windows can't vouch
for it either. If that matters to you, leave **Update now** alone and verify releases yourself.

## What it does not protect against

- **A hostile local network.** The panel is served over plain HTTP, so someone who
  can capture traffic on your network can read a session cookie. HTTPS isn't used
  because it needs a certificate that a home network can't get without either
  browser warnings or exposing the panel publicly. Don't use it on a network you
  don't trust.
- **An admin account that is compromised.** Admins can run programs on the host.
- **The internet, for the panel itself.** There is deliberately no port forwarding, and exposing the
  panel's own port to the internet is unsupported (it refuses such connections anyway). The community view is the one
  deliberate door, and it serves guests only, unless the owner switches on staff sign-in.
- **A weak or reused staff password, when staff sign-in from outside is on.** Lockouts slow guessing; they do not
  make a guessable password safe.
- **Another account on the same PC with administrator rights**, or malware running as your own Windows account.
  Limiting the data folder protects it from other ordinary accounts, not from those.
- **Code that hasn't been audited.** See the note in the README about how this
  project is built. It has an extensive automated test suite, but no independent
  security review.

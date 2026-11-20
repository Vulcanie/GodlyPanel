# Contributing

Thanks for taking an interest. This is a small project maintained by one person,
so a few notes keep things smooth.

## Ways to help that are always welcome

- **Bug reports** with what you did, what you expected, what happened, your Windows
  version, and the last lines of `data\logs\api.log` (it's safe to share: keys and
  webhooks are stored elsewhere).
- **A game that doesn't work.** Say which game, how you start it by hand, and what
  the panel did. Only the first 17 of the 93 games have been through a full real-install run
  ([Game support](docs/GAME_SUPPORT.md)), so reports on the others are especially useful. A
  working command line, the last lines of the game's log and its ports are the most useful
  things you can send.
- **A translation fix.** Spanish and German are beta. See [Translating GodlyPanel](docs/TRANSLATING.md).
- **Adding a game.** See [Adding a game](#adding-a-game) below.
- **Testing on a machine that isn't the maintainer's.** Every release so far has been
  tried on one PC. Reports from a different Windows setup, especially a clean one,
  are valuable.

## Setting up

You need Windows 10/11 and Node.js 22 or newer.

```powershell
git clone https://github.com/Vulcanie/GodlyPanel.git
cd GodlyPanel
npm run setup      # installs the app's and the interface's dependencies
npm run dev        # builds the interface and opens the app against ./data
```

`npm run dev:ui` runs the interface alone with hot reload; point it at a running
panel (see the note in the README under Development).

## Adding a game

Each game is data, not code: a game gets backups, mods, the file manager, moving to another PC and the rest by filling in what is
special about it.

1. **Research it first, with sources.** `docs/research/games/CONVENTIONS.md` is the brief, and `IMPLEMENT.md`, `EXTRACT.md` and
   `VERIFY.md` are the steps. The rule is that a setting, default, dropdown value or launch argument goes in only if a source is cited for
   it; anything unconfirmed is left unexplained rather than guessed.
2. **Pack file:** `games/<id>.toml` describes the game: install layout, ports, launch line, backup folders, log files, mods and settings files
   (schema: [docs/game-packs/schema-v1.md](docs/game-packs/schema-v1.md)). A game that needs an account the panel can't offer is built but
   left out of the listing, with a one-line comment saying why. `gp-games` has a golden-file test over every pack (`cargo test -p gp-games`).
3. **Interface side:** `ui/src/catalog/games/<type>.js` holds the game's settings, launch arguments and wording (what the (i) icons show).
4. **Tests:** the pack is covered by the shared pack tests in `rust/crates/gp-games`; add a golden entry there if the game has unusual
   rendering. An API-level check goes in `tests/api/`.
5. **Run it for real if you can:** `node tests/real/conformance.mjs --game <id>` installs it into a throwaway folder and runs the full
   lifecycle (see the safety notes at the top of that file). Add what you find to the game's `06-verification.md` and to
   [Game support](docs/GAME_SUPPORT.md).
6. **Regenerate the guides** (`npm run build:guides`): the game's settings and launch arguments appear in
   [Game settings](docs/GAME_SETTINGS.md) and [Launch arguments](docs/LAUNCH_ARGUMENTS.md) from the interface catalog.

## Documentation

The guides in `docs/` are plain Markdown, except four that are **generated** from the interface's help text and must not be edited by hand:
`PANEL_SETTINGS.md`, `SERVER_OPTIONS.md`, `GAME_SETTINGS.md` and `LAUNCH_ARGUMENTS.md`. Edit the text in `ui/src/help` (or the game's catalog in
`ui/src/catalog`) and run `npm run build:guides`; `npm run check:guides` (also run by `npm --prefix ui test`) fails when what is committed is out of
date. `node scripts/check-doc-links.mjs` checks that every link and heading anchor in the README, SECURITY.md, CONTRIBUTING.md and `docs/` resolves
(`npm test` runs it too). When you add a feature a person can see, add it to the README, the matching guide, and (if a message is new)
[What the messages mean](docs/WHAT_THE_MESSAGES_MEAN.md).

## Tests

```powershell
cd rust && cargo build -p godlyd   # the program the API tests run against (or set GP_GODLYD)
npm test                  # API tests, about 3-4 minutes (4 files at a time, to leave the machine usable)
npm --prefix ui test      # the interface's own unit tests (vitest), a few seconds
node scripts/i18n-check.mjs  # every translation against English (npm test runs it too)
node tests/ui/sections.mjs  # one browser test (see below); needs a built interface and a Chromium
```

What runs where:

| Tests | Where | Notes |
| --- | --- | --- |
| `tests/unit`, `tests/api` (`npm test`) | Every push and pull request, on **Linux** (4 parallel parts) and, for the ones that need real Windows tools, on **Windows** | Pushes to `main` and releases run the whole suite on Windows too |
| `ui/src/**/*.test.js` (`npm --prefix ui test`) | Every push and pull request, on Linux | Also checks the generated guides in `docs/` are current (`node scripts/build-guides.mjs --check`) |
| `tests/ui/*.mjs` (browser tests) | Every push and pull request, on Linux | Not part of `npm test`: they need `npm run build:ui` first and a Chrome or Chromium |
| `tests/real` | By hand | Real game installs |
| Package smoke tests | The `Shell packages` workflow | Install the package on a clean Windows 11, Ubuntu 22.04/24.04 and Debian 12 machine and check the panel answers |

The panel drives Windows programs (`tasklist`, `taskkill`, PowerShell, `cmd`, Windows' `tar`), so a plain Linux
machine can't run the real thing. The tests handle that in `tests/helpers/winEmulation.js`: off Windows it puts small
stand-ins for those programs (`tests/helpers/winshim`) ahead of them on the `PATH`, and the panel's own code runs
unchanged on top. That means `npm test` also works on Linux and macOS, which is what CI uses for speed. A test that is
only meaningful against the real tools says so with `windowsOnly("why")` and shows up as skipped elsewhere. If your
change adds a new call into Windows, the stand-in fails with `winshim: ... not supported`; teach it that one request (it is
a few lines in `tests/helpers/winshim/winshim.mjs`) and keep the test running on Windows too.

`node scripts/test-files.mjs windows` lists the files CI always runs on a real Windows machine (they start stand-in game
programs, read the process list, or are marked `windowsOnly`). Run just those with
`node --test $(node scripts/test-files.mjs windows)`.

**Browser tests** run one file at a time: `node tests/ui/workspace.mjs`. They start the panel against a throwaway folder
and drive the built interface in Chrome. `tests/ui/_chrome.mjs` finds the browser: `GP_CHROME` if you set it, else the
Chromium Playwright installs (`npx playwright-core install chromium`), else the usual Chrome locations. Set `GP_SHOTS` to a folder to
keep screenshots.

`npm run test:desktop` needs an interactive Windows desktop, so it runs on your machine. It only ever starts and stops
stand-in programs it creates itself; it won't touch real game servers.

Please add a test with a bug fix. The reasoning is in the history: several of the
project's real bugs only surfaced because a test existed to be surprised by them.
Tests boot the real API against a throwaway folder (`tests/helpers/instance.js`), so
they exercise what a user gets rather than mocks.

## Publishing a release (for the maintainer)

Releases are signed, and the app refuses to install one that isn't (see [SECURITY.md](SECURITY.md#updating)).

- **Once:** `node scripts/make-update-key.mjs` makes the key pair. Put the private key file's contents in the repository secret
  `UPDATE_SIGNING_KEY` (Settings → Secrets and variables → Actions), keep a private backup of the file (if it is lost, installed
  copies will refuse updates signed by a new key until they are reinstalled by hand), and make sure the printed public key is in
  `src/shared/updateKey.js`.
- **Each release:** push the version tag as before. The workflow signs `update-manifest.json` and attaches `update-manifest.json.sig`;
  with no secret that step fails and nothing is published. For a release made on this PC, `node scripts/sign-update.mjs dist --key <file>`.
- **Replacing the key:** add the new public key to `UPDATE_PUBLIC_KEYS` next to the old one, release signed with the old key, then
  switch signing to the new key in a later release, and drop the old public key after that.

## Pull requests

- Keep them focused: one change, with a sentence on **why**.
- Match the surrounding code's style; comments should explain *why* something is the
  way it is, since that's what is hard to recover later.
- Run `npm test` first.
- If you use an AI assistant for your change, that's fine (this project is built
  with one), but you are responsible for understanding and testing what you submit.

## Security issues

Please don't file these publicly. See [SECURITY.md](SECURITY.md).

---
tags: [adr]
status: accepted
---
# ADR-009 Testing and parity

The existing suite is the contract: `tests/api` (73 files), `tests/unit` (184), `tests/desktop`, `tests/clean-machine`, plus fakes in `tests/helpers` (`fakeGame`, `fakeS3`, `fakeDiscord`, `winshim`).

1. **API suite runs against any base URL.** S0 refactors `tests/helpers/instance.js` so a test can boot either the Node server (default) or an external binary (`GP_TARGET=rust ./godlyd`). The same tests must pass on both. Tests that reach into Node internals are classified as *unit (port)* and re-written in Rust.
2. **Golden recordings.** For endpoints with rich responses, S0 records request/response pairs from Node as JSON fixtures; Rust is checked against them (insta snapshots), field order and error shapes included, since the UI depends on them.
3. **Fake game server** (`fakeGame.js`) is re-implemented as a tiny cross-platform Rust test binary so process-engine tests run on both OSes.
4. **Windows-emulation tests** (`winEmulation.js`, `winshim`) exist so Windows logic can be tested from Linux CI; the Rust equivalents are trait mocks of `gp-platform`.
5. **Property + fuzz tests** for paths, archives, protocol parsers, config parsers.
6. **CI matrix:** Windows 2022, Ubuntu 22.04/24.04, Debian 12. Clean-machine smoke test (`tests/clean-machine/smoke.mjs`) runs on both.
7. **Real-game smoke** (`tests/real/*`) stays manual/nightly per game; results land in the [[Linux Game Matrix]].

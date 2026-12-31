# The old panel's game loader, for the interface tests only

The interface tests check each game's forms against what the panel writes for that game. The files here are copied from the
last Node version of the panel (`git show 2de4bbf~1:src/server/...`) and read the same `games/*.toml` packs. Nothing in the
panel imports them. The Rust renderer is checked against this code's output (`rust/crates/gp-games/tests/golden.rs`), so a
change to how Rust renders a pack is not seen here until the golden file changes too.

`platform/index.js`, `services/modpackService.js` and `games/packInstall.js` are stand-ins: no test installs anything.

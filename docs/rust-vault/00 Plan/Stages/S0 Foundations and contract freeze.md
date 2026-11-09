---
tags: [stage]
stage: S0
size: M
depends: []
status: not-started
---
# S0 Foundations and contract freeze

**Goal:** Turn the current behaviour into a testable contract so every later stage has an oracle, and set up the empty Rust workspace + CI.

## Scope
- Make `tests/helpers/instance.js` able to target an external base URL / binary (`GP_TARGET`), see [[ADR-009 Testing and parity]].
- Classify every test in `tests/api` (73) and `tests/unit` (184): *contract* (HTTP-level, reusable), *port* (re-write in Rust), *node-only* (drop).
- Record golden request/response fixtures from the Node server for rich endpoints (servers list, status, settings, activity, backups, users).
- Write the HTTP contract doc from the route inventory ([[Inventory Index]]): every route, auth level, request/response shape, SSE events.
- Freeze the data-dir contract: list every file under the data dir, its owner, schema, and who writes it ([[ADR-007 Data compatibility]]).
- Create `rust/` Cargo workspace (empty crates from [[Target Architecture]]), `rust-toolchain.toml`, `deny.toml`, clippy config, CI jobs (Windows + Ubuntu) that only build and lint.
- Decide [[Open Decisions]] D-01..D-07.

## Deliverables
- `docs/contract/` (routes, data files, SSE events), `tests/fixtures/golden/`, workspace skeleton, CI green.

## Exit criteria
- API suite runs unchanged against Node via the new harness path.
- Every route in `src/server/routes` appears in the contract doc (script checks route list vs doc).
- `cargo build` and `cargo clippy -D warnings` pass in CI on both OSes.

## Risks
Hidden coupling: tests that import server modules directly (see [[Risk Register]] R-04).

## Inventory findings (from [[tests-harness]])
- Add `GP_TARGET` / `GP_TEST_BASE` / `GP_TEST_BINARY` in `tests/helpers/instance.js` (`startInstance`, around lines 181 and 194).
- 39 in-process API test files import `app.js` and must be converted to HTTP before they can act as the parity oracle. Budget this explicitly; it is the largest S0 task. Classify each file as HTTP-only, internals, or data-dir (classification table is in the inventory).
- Data-dir-reading tests either pin the on-disk format (ADR-007) or move their assertions behind the HTTP API.
- Capture the five uncatalogued permission names as a documented contract quirk ([[http-surface-util-config]]).

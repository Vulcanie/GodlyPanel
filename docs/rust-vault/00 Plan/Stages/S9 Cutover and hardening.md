---
tags: [stage, rust]
stage: S9
size: M
depends: [S5, S6, S7, S8]
status: not-started
---
# S9 Cutover and hardening

**Goal:** Remove Node and the proxy; make Rust the only backend; do the security and performance pass.

## Scope
- Delete the proxy path and the Node server, `src/server`, Electron main; retire the old test harness target.
- Data migration (`godlyctl migrate`): schemaVersion everywhere, `/` paths, with automatic backup and dry run ([[ADR-007 Data compatibility]]).
- Security review per [[ADR-008 Security posture]]: fuzz archives/paths/protocols/config parsers, `cargo audit`, `cargo deny`, dependency vendoring, review every `unsafe` block.
- Performance baseline vs Node: idle RSS, startup time, 100-server load test, SSE fan-out.
- Docs: README, install guides, REMOTE_ACCESS, upgrade notes; changelog entry marking 1.0.
- Beta channel period with opt-in users before stable.

## Exit criteria
- All contract tests pass with no Node present.
- Beta ran ≥ 2 weeks with no data-loss or orphan-process bugs open.
- Security review findings all fixed or accepted in writing.

## Risks
Irreversible migration; mitigated by pre-migration backup and a documented downgrade path. [[Risk Register]] R-11.

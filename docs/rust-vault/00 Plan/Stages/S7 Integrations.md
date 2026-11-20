---
tags: [stage, rust]
stage: S7
size: L
depends: [S3]
status: done-in-code
---
# S7 Integrations

**Goal:** Discord bot, webhooks, email (SMTP), SMS/push if present, audit feed, public status/embeds, any OAuth-like links.

## Scope
- `gp-integrations`: Discord (slash commands, status embeds, audit feed; library choice made here after reading `discordBot.js`), generic webhooks, SMTP via lettre, rate-limit/backoff handling (`retry_after`).
- Notification routing rules and templates; test-send endpoints.
- Can proceed in parallel with S4/S5 because it only needs S3 (auth, settings, SSE); server-state reads go through the proxy until S4 lands, then through in-process calls.

## Exit criteria
- `fakeDiscord` and SMTP-capture tests pass on Rust.
- Slash-command parity checklist signed off against a real test guild (**the user's job, see below**).

## Risks
Discord library maturity and gateway intents; secrets handling. [[Risk Register]] R-09.

## Result (done in code)
Decisions in [[ADR-015 Integrations ownership]]; handover and fallback in [[Runbook GP_INTEGRATIONS_OWNER]]; briefs in [[S7 wave briefs]]. Flag: `GP_INTEGRATIONS_OWNER=rust` (needs the ops owner, so also content and process), default `node`. No Discord framework: the gateway client is `tokio-tungstenite` plus `reqwest`, as `fakeDiscord` expects (R-09 answered by owning the small protocol surface the bot uses).

| Piece | Where | Evidence |
|---|---|---|
| Webhook poster, status message (edit in place), update alerts, `retry_after` | `gp-integrations::webhook` | unit tests against a local axum server |
| SMTP (lettre) | `gp-integrations::email` | tests against a fake SMTP server that captures the message |
| Alert routing, labels, 10 min throttle, destination-stale rule, test send | `gp-integrations::notify` | unit tests with a fake clock |
| Audit feed (batch, escape, 429 requeue) | `gp-integrations::audit` | unit tests |
| Gateway bot and slash commands, dashboard text | `gp-integrations::{bot, dashboard}` | fake gateway built on `tokio-tungstenite` mirroring `fakeDiscord.js` |
| Daemon wiring: ports, status post timer, update-alert path, loopback routes | `gp-api::integrations`, `godlyd` | `integrations_routes` (4 tests: key gate, forwarded event reaches alert and audit, daemon event via live feed, test send) |
| Node side | `integrationsClient.js` and gating in `notifier.js`, `auditFeed.js`, `discordService.js`, `discordBot.js`, `activityLog.js`, `routes/settings.js` | Node suites below |

Test runs on this machine:
- Rust workspace: `cargo fmt`, `cargo clippy --workspace --all-targets -D warnings`, `cargo test --workspace`: **1457 pass, 0 fail** (153 in `gp-integrations`). Linux cross-check (`--no-default-features --target x86_64-unknown-linux-gnu --all-targets`) clean for gp-integrations and gp-api.
- Full Node API run against Rust (`GP_TARGET=rust` with the process, content, ops and integrations owners all `rust`; all API files except `selfUpdate` and `signedUpdates`; concurrency 4): **721 of 721 pass**, the same count as S6.
- The same files with no flags (Node owner): **718 of 718 pass**, no regression.
- The suites that exercise Node's own implementation in process (`auditTrail`, `destinationAlerts` through `startInProcess`) force the owners to `node` in `tests/helpers/inprocess.js`; they pass 49/49 together with `discordBot` and `discordAddress` against the integrations owner.
- Live check: the real update webhook (the panel's own, authorised by the user) took one marked message `[S7 test]` through the Rust `send_update_alert` path and the call returned success (about 5 s round trip). The test is `gp-integrations/tests/live_update_webhook.rs`, ignored by default, URL never printed.

## Exit criteria and the evidence for each
| Criterion | Evidence |
|---|---|
| `fakeDiscord` tests pass on Rust | `discordBot.test.js` and `discordAddress.test.js` run against the daemon's bot (`GHP_DISCORD_API`, `GHP_DISCORD_GATEWAY`) inside the 721; the Rust fake-gateway tests in `gp-integrations::bot` |
| SMTP-capture tests pass on Rust | `gp-integrations::email` against a fake SMTP server; test send through `POST /api/settings/notifications/test` |
| Slash-command parity signed off against a real test guild | **Not done here.** Left for the user, see below |

## Fixes over Node (ADR-015, tested)
A 429 on any webhook (not only the audit feed) waits what Discord asked (at most 30 s) and retries once. A webhook URL, token or password never appears in a log line or error text.

## Deviations and things found
- The Minecraft heap line in the status post is absent under the Rust owner (the Rust poller has no `jcmd` reading yet, as in S4).
- The join address in `/status` is `network.publicAddress` plus the game port; the status post also falls back to the hand-typed `joinAddress`.
- Not ported: `hasAdministratorPermission` (unused in Node). A lone-surrogate edge in the 1 900 char cut differs from JS string slicing. Gateway REST error texts read "fetch failed" and "The operation was aborted due to timeout" to match Node's.
- The roadmap row also names cloudflared, tailscale and the community pages; the stage scope and [[ADR-015 Integrations ownership]] cover notifications and Discord only, so those stay on Node (nothing in them changed). Pick them up in S9 or S10 if they should move.
- Desktop notification stays in Node (it is a message to the Electron parent; S8 replaces it).

## Left for the user's machines
Decided 2026-11-19: the real-guild sign-off (checklist in [[Runbook GP_INTEGRATIONS_OWNER]]) is batched into one mass checklist and test pass after the main implementation waves are complete, not done per stage.

1. **Slash-command parity checklist on a real test guild** (`/status`, `/start`, `/stop`, `/restart`, `/backup`, `/say`, autocomplete, admin role check, ephemeral replies). This is the exit criterion only a real guild can give.
2. A real SMTP server (TLS and STARTTLS) and the real Discord gateway for a longer soak.
3. Remove `C:\gp-baseline-target` if it still exists (left from S6 baselines).

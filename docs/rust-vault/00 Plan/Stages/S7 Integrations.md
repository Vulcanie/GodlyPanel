---
tags: [stage, rust]
stage: S7
size: L
depends: [S3]
status: not-started
---
# S7 Integrations

**Goal:** Discord bot, webhooks, email (SMTP), SMS/push if present, audit feed, public status/embeds, any OAuth-like links.

## Scope
- `gp-integrations`: Discord (slash commands, status embeds, audit feed; library choice made here after reading `discordBot.js`), generic webhooks, SMTP via lettre, rate-limit/backoff handling (`retry_after`).
- Notification routing rules and templates; test-send endpoints.
- Can proceed in parallel with S4/S5 because it only needs S3 (auth, settings, SSE); server-state reads go through the proxy until S4 lands, then through in-process calls.

## Exit criteria
- `fakeDiscord` and SMTP-capture tests pass on Rust.
- Slash-command parity checklist signed off against a real test guild.

## Risks
Discord library maturity and gateway intents; secrets handling. [[Risk Register]] R-09.

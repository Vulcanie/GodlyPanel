---
tags: [adr, rust, s7]
status: accepted
---
# ADR-015 Integrations ownership (S7)

Same pattern as [[ADR-012 Process ownership and handover]], [[ADR-013 Content ownership and servers.json]] and [[ADR-014 Backups scheduler and ops ownership]]: one flag, Node stays the fallback until S9.

## Decisions
1. **Flag `GP_INTEGRATIONS_OWNER=rust`** (default `node`). It needs `GP_OPS_OWNER=rust` (so the daemon has the engine, content and ops it must act on); `godlyd` refuses to start otherwise.
2. **What moves to `godlyd` (crate `gp-integrations`):** the alert webhook, the audit feed (batched, `retry_after`), SMTP email, the Discord status message (edited in place), the update-alert webhook, the Discord gateway bot and its slash commands, the notification routing (event list, 10 min throttle, destination-stale rule) and the test send.
3. **What stays in Node:** the desktop notification (it is `process.send` to the Electron parent; S8 replaces it), and the settings and secrets routes and files (Rust reads `config.json` and the secrets file per call, as Node does, so a change takes effect at once).
4. **Events.** The daemon already writes the process, backup, schedule, disk and update events. Node still writes `auth.*`, `admin.*`, `community.*` and `panel.update_*`; under the flag Node forwards each one to the daemon (`POST /internal/integrations/event`, key `x-gp-proxy-key`, loopback) after writing its own log line. Node's notifier then does the desktop channel only.
5. **Settings changes.** After `PUT /api/settings` or `/secrets` Node calls `POST /internal/integrations/apply`; the daemon re-reads and starts, stops or restarts the bot. `GET /api/settings/discord-bot` and `POST /api/settings/notifications/test` answer from the daemon (the test merges Node's desktop result).
6. **Libraries (R-09).** The Node bot already speaks the gateway by hand over a plain WebSocket and REST (no library). Rust does the same: `tokio-tungstenite` for the socket, `reqwest` for REST and webhooks, `lettre` for SMTP. No Discord framework: the bot only needs HELLO, IDENTIFY with intents 0, heartbeat, RESUME-less reconnect, READY and INTERACTION_CREATE. A framework would add weight and a second place for gateway rules to differ from Node's, which the `fakeDiscord` tests pin.
7. **Test hooks kept:** `GHP_DISCORD_API` and `GHP_DISCORD_GATEWAY` override Discord's addresses, as in Node.
8. **Secrets** are read, never logged; a failed post logs the status and not the URL.

## Fixes over Node (tested)
- `retry_after` handling on every webhook, not only the audit feed (one retry, capped at 30 s).
- The webhook URL never appears in a log line or an error message.

## Known gaps accepted for S7
- Real Discord guild sign-off (slash-command parity) is the user's; the test-send and the update webhook the user provided are used for a smoke test.
- Desktop notifications stay in Node until S8.

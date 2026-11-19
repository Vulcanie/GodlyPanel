---
tags: [runbook, rust, s7]
---
# Runbook: who runs notifications and Discord (`GP_INTEGRATIONS_OWNER`)

Decided in [[ADR-015 Integrations ownership]]; same pattern as [[Runbook GP_OPS_OWNER]]. Until S9 both owners exist; **node** is the default and the fallback.

## What the flag does
| | `node` (default) | `rust` |
|---|---|---|
| Alert webhook, SMTP mail, the 10 min throttle, event routing | Node | `godlyd` (`gp-integrations::notify`) |
| Audit feed (sign-ins, admin actions, batched) | Node | `godlyd` (`audit`) |
| Discord status post (one message, edited in place) | Node (`pollingService`) | `godlyd`, once per polling round (`integrations/status_post.rs`) |
| Update alerts (update webhook) | Node | `godlyd`; Node's own update flow forwards to `/internal/integrations/update-alert` |
| Discord gateway bot and slash commands | Node (`discordBot.js`) | `godlyd` (`bot`) |
| Test send (`POST /api/settings/notifications/test`), bot state (`GET /api/settings/discord-bot`) | Node | Node route, answered by the daemon (desktop result stays Node's) |
| Desktop notification | Node | Node (it is a message to the Electron parent; S8 replaces it) |
| Settings and secrets routes and files | Node | Node (the daemon reads `config.json` and `secrets.json` on every use) |

Set `GP_INTEGRATIONS_OWNER=rust` for **both** processes. It **requires** `GP_OPS_OWNER=rust` (and so content and process owners); `godlyd` refuses to start otherwise.

Events: the daemon sees what it writes (process, backup, schedule, disk, update). Events only Node writes (`auth.*`, `admin.*`, `community.*`, `panel.update_*`) are forwarded by Node to `POST /internal/integrations/event` (loopback, key `x-gp-proxy-key`). Events the daemon wrote are never sent back, so nothing loops. After Settings or secrets change, Node calls `/internal/integrations/apply` and the daemon starts, stops or restarts the bot at once.

## Turning it on
1. Start `godlyd` with all four owner flags. The log has `the integrations owner is on`.
2. Restart the Node app with the same four flags.
3. Settings → Notifications → Send test: the webhook and email results come back from the daemon.
4. Settings → Discord: the bot status shows `online` within a few seconds when it is on.

## Falling back to Node
1. Remove `GP_INTEGRATIONS_OWNER` (or set `node`) for the Node app and restart it. **Do this first**: Node posts, mails, audits and runs the bot itself again.
2. Restart `godlyd` without the flag (or stop it).
3. Nothing on disk changes: the status message id file (`state/discord-message-id.json`) is the same in both owners, so the status post is edited, not duplicated.

Never leave `godlyd` on `rust` while Node is on `node` too: the bot would connect twice and every alert would go out twice.

## Differences from Node (on purpose, tested)
- A 429 from any webhook (not only the audit feed) waits what Discord asked (at most 30 s) and retries once.
- A webhook URL, token or password never appears in a log line or an error message.

## Known gaps (accepted for S7)
- The Minecraft heap line in the status post is missing under the Rust owner (the Rust poller has no `jcmd` reading yet, as in S4).
- The join address in the `/status` reply and the status post is the public address plus the game port; the hand-typed `joinAddress` fallback is only used by the post.
- The real-guild slash-command sign-off, a real SMTP server and the real Discord gateway are for the user's machines.

## Real-guild sign-off checklist (S7 exit criterion)
Test server: `Ark-Ragnarok`. Needs a Discord application with a bot in a test guild; in Settings → Discord set the application id, guild id and bot token (user enters them), turn the bot on, run with all four owner flags.
1. Settings → Discord shows `online` and the commands appear in the guild (`registered`).
2. Autocomplete lists the servers; typing part of a name finds `Ark-Ragnarok`.
3. `/status` (with and without a name): online flag, players, join address.
4. A user without the admin role is refused on `/start`, `/stop`, `/restart`, `/backup`, `/say`; replies are ephemeral.
5. `/start`, `/restart`, `/stop` on `Ark-Ragnarok` (a second command while busy answers "busy"); the activity log shows `discord.command`.
6. `/backup` makes a manual backup; `/say hello` reaches the game chat as `[Discord] name: hello`.
7. Kill the network for a minute: the bot reconnects (backoff 2, 5, 15 s) and shows `online` again.
8. Fall back to `node` (steps above) and repeat 1 and 3.

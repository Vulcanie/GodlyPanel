---
tags: [adr, rust, routes]
status: accepted
stage: S3
---
# ADR-011 S3 route ownership

## Problem
S3 says `godlyd` "owns auth/users/settings/static UI/activity/SSE". Porting all of that in one stage would also mean porting the SSE hub, the activity reader and about 25 settings routes whose logic belongs to other subsystems (backups, Discord, storage, updates). Each of those gets rewritten in its own stage anyway.

## Decision
`godlyd` answers these itself in S3; everything else is proxied to Node with the caller's identity ([[ADR-010 Trusted identity forwarding]]).

| Route | Owner |
|---|---|
| `POST /api/auth/login`, `POST /api/auth/logout`, `GET /api/auth/me` | Rust |
| `GET/PUT /api/auth/preferences`, `POST /api/auth/change-password` | Rust |
| `GET /api/auth/sessions`, `POST /api/auth/sessions/revoke-others`, `DELETE /api/auth/sessions/:id` | Rust |
| `GET /api/users/sessions`, `DELETE /api/users/sessions/:id`, `DELETE /api/users/:id/sessions` | Rust (admin) |
| `GET /api/setup/status` | Rust |
| `POST /api/auth/join`, `POST /api/setup/admin` | Node creates the account; Rust then issues the sign-in and swaps the `gp_session` cookie |
| `GET /api/setup/folder-defaults`, `POST /api/setup/check-folder`, `POST /api/setup/admin` | Rust checks "this computer only" first (`setup_local_only`), then proxies |
| Other `/api/users/*` (create, role, disable, delete, password) | Node; they bump `sessionVersion`, which Rust sees by re-reading `users.json` |
| Settings, activity reader, SSE hub, `GET /api/platform`, all server/backup/file routes | Node until their own stage |

## Consequences
- The S3 exit criterion "contract tests for owned routes pass" applies to the routes in the table. The rest are covered by the full-suite run with `GP_TARGET=rust`.
- `admin.action` activity lines for the four session-ending routes are written by Rust, since Node no longer sees those requests.
- Both programs edit `users.json`; each re-reads it when its size or time changes (Rust: `AppState::sync_users`; Node: `refreshFromDisk` under `GP_TRUSTED_PROXY=1`).
- Node closes live streams of a sign-in that Rust ended by watching `sessions.json` once a second (`dropEndedStreams`).
- Known limits: Rust-written audit lines reach the activity page on its next refresh, not live (the SSE hub is still Node); the community listener runs without the daemon, so its sign-ins are not shared.

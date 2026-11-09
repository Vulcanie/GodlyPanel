---
tags: [adr]
status: accepted
---
# ADR-005 Rust stack

| Concern | Choice | Notes |
|---|---|---|
| Runtime / HTTP | tokio, axum, tower-http | SSE via axum; multipart via axum-extra |
| Serialization | serde, serde_json, toml | **Keep JSON key order and unknown fields** where files are user-edited (`serde_json` with `preserve_order`, `#[serde(flatten)]` for extras) so old/new can share files |
| HTTP client | reqwest + rustls | no OpenSSL → easy static Linux builds |
| Auth | bcrypt (Node `bcryptjs` hashes are compatible), jsonwebtoken | existing password hashes keep working |
| Archives | zip, tar + flate2, (7z via external if needed) | mirror `archiveFormats.js` detection |
| S3 | aws-sdk-s3 or rust-s3 | replaces hand-written `s3Client.js`; keep the `fakeS3` test |
| Email | lettre | replaces nodemailer |
| Discord | twilight (or serenity) | decide in S7 after reading `discordBot.js`; slash-command surface is what matters |
| Game query | `gamedig` Rust crate where it covers the game; own A2S/Minecraft otherwise | node `gamedig` covers more games; gap list produced in S4 |
| RCON | own small implementation (Source RCON + Minecraft) | protocol is tiny; `rcon-client` behaviour is the spec |
| System stats | sysinfo | + `/proc` direct for per-process on Linux |
| Logging | tracing + tracing-appender | rotation like `apiSupervisor` (10 MB × 3) |
| Tests | cargo test, proptest, wiremock, insta (snapshots) | plus the shared JS API suite ([[ADR-009 Testing and parity]]) |
| Scripting escape hatch | mlua (Lua 5.4, sandboxed) | only if D-06 accepted |
| Lint | clippy `-D warnings`, `cargo deny`, `cargo audit` in CI | |

**Binary:** static musl build on Linux if all deps allow, else glibc 2.31 baseline; Windows MSVC. Release profile: LTO, `panic = abort` is **not** used (crash isolation per request needs unwinding).

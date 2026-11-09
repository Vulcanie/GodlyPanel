---
tags: [adr]
status: accepted
---
# ADR-008 Security posture

Rust removes memory-corruption bugs in the native parts. The panel's real exposure is logic: it takes user input and turns it into file paths, process arguments and remote-admin commands. Plan around that.

- `#![forbid(unsafe_code)]` in every crate except `gp-platform`.
- **Paths:** one `SafePath` type (port of `util/safePath.js`) is the only way to build a path from user input; reject `..`, absolute paths, reserved names, symlink escapes (resolve + prefix check, on Linux also check with `openat2`/`O_NOFOLLOW` where practical). Property tests with proptest.
- **Process args:** argv vectors only, never a shell string ([[ADR-003 Game packs as data]]). Field values are validated per field type from the pack.
- **Auth:** keep existing semantics (bcrypt, JWT, `sameOrigin`, `lanOnly`, login limiter, security headers). Add constant-time comparisons, session revocation tests.
- **Secrets:** same secrets dir (`.godlypanel-secrets/`), mode 0600 on Linux; redact in logs by type, not by regex.
- **Self-update:** signature verification (`util/updateSignature.js`) ported first and fuzzed; update payloads never executed before verification.
- **Supply chain:** `cargo deny`, `cargo audit`, `Cargo.lock` committed, no build scripts from unknown crates, vendored on release.
- **Review gate:** [[S9 Cutover and hardening]] includes a full security review plus fuzzing of archive extraction, path handling and the protocol parsers.
- **Linux:** the daemon refuses to run as root unless `--allow-root`; game servers can run under a separate user (S10).

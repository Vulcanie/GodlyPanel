---
tags: [adr]
status: accepted
---
# ADR-001 Strangler migration, not a big-bang rewrite

**Decision:** Build the Rust daemon next to the Node server. `godlyd` listens on the public port and handles the routes it owns; every other request is reverse-proxied to the Node server on a loopback port. Each stage moves a set of routes and the services behind them. [[S9 Cutover and hardening]] deletes the proxy and Node.

**Why:** The app is ~29k lines with ~100 services and keeps changing. A big-bang rewrite means months with nothing shippable, a moving target, and one huge parity bug hunt at the end. The strangler approach ships every stage and keeps a working fallback.

**Consequences**
- State must be shared safely during overlap: only one side may *own* a given file/service at a time. Each stage note lists which side owns which data files ([[ADR-007 Data compatibility]]).
- Process ownership is the hard boundary: running game servers must be owned by exactly one supervisor. [[S4 Process engine]] moves the whole process area in one step; it is not split.
- Node-side SSE events must be forwarded or re-emitted by Rust so the UI keeps one stream.

**Rejected:** big-bang rewrite (above); wrapping the Node app in a Rust launcher only (does not remove Node, no benefit).

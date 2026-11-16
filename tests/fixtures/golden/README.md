# Golden fixtures

Recorded request/response pairs from the Node panel, one JSON file per request, in the order they are sent.
The Rust rewrite must answer each request with the same JSON (field order and error shapes included), so these
are its contract. Volatile values are placeholders: <DATA_DIR>, <BASE>, <TIMESTAMP>, <UUID>, <TOKEN>, <NUM>, <PORT>, <COOKIE>.
A response marked `"mode": "shape"` in the scenario is recorded as its structure only (every leaf is a type name).

- Re-record: `node scripts/record-golden.mjs` (deletes this folder's contents first).
- Check: `node --test tests/api/golden.test.js` runs the scenario on a fresh panel and compares with these files.
- The scenario and the normalising rules live in tests/helpers/golden.js.

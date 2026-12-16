# Agent Notes

## Source of truth

- `commits` and `versions` are the source of truth and are append-only.
  Never update or delete their rows; triggers enforce this.
- Every other table (`heads`, `field_changes`, `accounts`, `commodities`,
  `prices`, `transactions`, `postings`, `tags`) is derived. It must be
  reproducible by `Store::rebuild` from `versions` alone.
- Derived tables are updated through one path, `record_version` in
  `src/store.rs`, both when committing and when rebuilding. Do not add a
  second way to project records.
- A commit's hash covers its id, previous hash, writer, note, timestamp and
  versions (sorted by entity id, bodies as stored canonical JSON). Changing
  what is hashed breaks `verify` for existing books.

## Model

- Use hledger's vocabulary: transaction, posting, account, commodity,
  price, cost (unit/total), status (pending/cleared), tag, account type.
- Records are written whole. Postings and tags live inside their
  transaction's version; posting ids are server-assigned and stable.
- Transactions order by `(date, order key, id)`. Order keys come only from
  `src/order.rs` and only change through a `move` change.
- Transactions must balance when written (`src/balance.rs`).

## Code layout

- `src/model.rs`: records, requests and results shared by every mode.
- `src/store.rs`: SQLx persistence, commits, history, verify, rebuild. Keep
  writes inside `BEGIN IMMEDIATE` transactions with bound parameters.
- `src/reports.rs`: reports over derived tables. Stream rows; do not load
  every posting or entity into memory.
- `src/server.rs` / `src/client.rs`: HTTP server and SDK client. Both must
  stay in step with the `Books` trait in `src/lib.rs`.
- `src/main.rs`: the CLI. Output is always JSON; errors are
  `{"error": ...}` with a non-zero exit code.
- Reports and commands reject options they do not use.

## Tests and build

- Unit-test pure logic next to it; put behaviour that touches SQLite, HTTP
  or the CLI in `tests/books.rs`. Scenarios that matter to SDK users should
  run against both `Store` and `Client`.
- Run `cargo fmt --check`, `cargo clippy --all-targets` and `cargo test`
  after Rust changes.

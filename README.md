# counterfoil

Immutable double-entry books on SQLite, using hledger's vocabulary:
transactions, postings, accounts, commodities, prices, costs, statuses and tags.
It runs three ways: a Rust library you embed, an HTTP server, and a CLI that
can work on a local file or a server. Every command and endpoint speaks JSON.

A counterfoil is the half of a cheque or receipt you keep: the permanent
record of what was issued.

## Why counterfoil exists

Counterfoil is books for agents first.

More and more bookkeeping will be written by software agents: one imports
bank statements, another files expenses from receipts, a third reconciles
invoices. Agents are fast, but they make mistakes, and several of them
writing to the same books at once is a multiplayer problem. Accounting is an
unforgiving domain. A wrong amount, a silently overwritten entry or a lost
edit is not a cosmetic bug; exactness is the whole point.

So counterfoil is built around three promises:

- **Nothing is ever lost.** Every write is an append-only commit. A mistake
  is fixed by a new commit, and the mistake stays visible in the history,
  with who made it and when.
- **Nobody overwrites anybody.** Every update names the version it expects.
  If another agent or person changed that record first, the write fails with
  a conflict instead of clobbering their work.
- **The books always add up.** A transaction that does not balance is
  rejected at the door, and `verify` proves the history has not been
  tampered with.

### Inspired by plain-text accounting

[Ledger](https://ledger-cli.org), [hledger](https://hledger.org) and
[Beancount](https://beancount.github.io) showed that double-entry books can be
simple, honest and owned by you. Counterfoil keeps their vocabulary on
purpose: accounts, transactions, postings, commodities, prices, costs,
statuses and tags mean exactly what they mean there, and the reports
(`balance`, `register`, `balancesheet`, `incomestatement`) behave the same
way.

Plain text works beautifully for one person and a text editor. It works less
well for many concurrent writers that talk JSON: there is no record identity,
no per-record concurrency check, and history lives in whatever version
control you remember to use. Counterfoil keeps the model and moves the
storage into SQLite, where every record has a stable id and every change is a
commit.

### Inspired by Datomic

From [Datomic](https://www.datomic.com) comes the idea that the database is an
accumulation of facts over time. Counterfoil never updates in place: commits
and record versions are append-only, enforced by SQLite triggers, and the
current tables are only a projection that `rebuild` can regenerate. You can
read any record as of any commit and ask who changed a single field.

### Simple on purpose

One SQLite file, one binary. No daemon you must run, no schema you must
design, no plugin system. Use it as a library, a CLI or an HTTP server; they
share one model and every command speaks JSON, which is what agents read and
write best.

## A quick tour

```sh
cargo build --release
export COUNTERFOIL_BOOKS=demo.sqlite
cf=./target/release/counterfoil

# Open some accounts
$cf --writer asha add account --data '{"name":"Assets:Bank","type":"asset"}'
$cf --writer asha add account --data '{"name":"Expenses:Food","type":"expense"}'
$cf --writer asha add account --data '{"name":"Income:Salary","type":"revenue"}'

# Record a salary and a lunch; the last posting's amount is inferred
$cf --writer payroll-agent add transaction --data '{"date":"2025-04-01","description":"April salary","postings":[{"account":"Assets:Bank","amount":"INR 100000"},{"account":"Income:Salary"}]}'
$cf --writer expense-agent add transaction --data '{"date":"2025-04-03","description":"Lunch","tags":[{"name":"trip","value":"goa"}],"postings":[{"account":"Expenses:Food","amount":"INR 500"},{"account":"Assets:Bank"}]}'

# Reports, in hledger's terms
$cf balance
$cf register food
$cf incomestatement -M

# An unbalanced transaction is rejected
$cf --writer expense-agent add transaction --data '{"date":"2025-04-04","description":"Oops","postings":[{"account":"Expenses:Food","amount":"INR 500"},{"account":"Assets:Bank","amount":"INR -400"}]}'
# {"error":{"code":"unbalanced","residual":[{"commodity":"INR","quantity":"100"}]}}

# Who changed what, and is the history intact?
$cf history --id 5
$cf verify
# {"commits":5,"ok":true}
```

## How it stores the books

- **Commits are the source of truth.** Every write is one commit: who
  (`writer`), when, an optional note, and a new version of each record it
  changed. Commits and versions are append-only; SQLite triggers reject any
  `UPDATE` or `DELETE` on them.
- **Records are written whole.** A transaction version contains its postings
  and tags. Postings keep stable ids across versions.
- **Field-level history comes from comparing versions.** One commit that
  changes a description and an amount records two field changes, both
  attributed to that commit's writer. Ask for `history` of a record or a single
  field (`name`, `postings[12].amount`, `tags[trip]`).
- **Commits are hash-chained.** `verify` recomputes the chain and reports the
  first commit that no longer matches.
- **Current state is plain tables** (`accounts`, `transactions`, `postings`,
  …) kept up to date in the same SQLite transaction as each commit.
  `rebuild` regenerates them from the versions.
- **Order without positions.** Postings and tags keep their list order.
  Transactions sort by date, then by a fractional order key the server
  assigns. Moving a transaction writes a new key for that transaction only;
  neighbours are never renumbered.
- **Optimistic concurrency per record.** Updates, deletes and moves name the
  version they expect. If someone else changed that record first, the commit
  fails with a `conflict`; edits to other records never conflict. A commit can
  also set `expect_head` to fail if anything at all changed.
- **Transactions must balance.** Each commodity sums to zero (postings with a
  cost count in the cost's commodity). One posting may omit its amount; it is
  inferred.

## Build and test

```sh
cargo build --release
cargo test
```

## CLI

The books file defaults to `counterfoil.sqlite`; set `--books` or
`COUNTERFOIL_BOOKS`. Set `--writer` (or `COUNTERFOIL_WRITER`) to record who
made each commit.

```sh
./target/release/counterfoil --writer asha add account --data '{"name":"Assets:Bank","type":"asset"}'
./target/release/counterfoil --writer asha add transaction --data '{"date":"2025-04-03","description":"Lunch","tags":[{"name":"trip","value":"goa"}],"postings":[{"account":"Expenses:Food","amount":"INR 500"},{"account":"Assets:Bank"}]}'
./target/release/counterfoil show --id 2
./target/release/counterfoil --writer ravi update --id 2 --expect 2 --data '…the full record with posting ids…'
./target/release/counterfoil move --id 5 --expect 4 --before 2
./target/release/counterfoil history --id 2 --field description
./target/release/counterfoil balance -M -X USD --depth 2
./target/release/counterfoil bs -p 2025 -H
./target/release/counterfoil register food --limit 20
./target/release/counterfoil verify
```

Reports: `accounts`, `commodities`, `prices`, `print`, `register` (`reg`),
`balance` (`bal`), `balancesheet` (`bs`), `incomestatement` (`is`). They take
account regexes, `--not`, `--tag NAME[=VALUE]`, `-b`/`-e`/`-p` dates,
`--depth`, `-D/-W/-M/-Q/-Y` intervals, `-X` valuation at period end, `-B` cost,
`-H` historical balances, and `--limit`/`--offset`. A report rejects options it
does not use. Amounts keep their natural signs (income is negative).

`commit --data` takes a full commit request, so one commit can create, update,
delete and move several records at once:

```json
{"writer": "asha", "note": "month end", "changes": [
  {"op": "put", "kind": "price", "body": {"date": "2025-04-30", "commodity": "USD", "price": "INR 85"}},
  {"op": "put", "id": 12, "kind": "account", "expect_version": 3, "body": {"name": "Assets:Savings"}},
  {"op": "delete", "id": 40, "expect_version": 9},
  {"op": "move", "id": 41, "expect_version": 10, "after": 39}
]}
```

## HTTP server

```sh
./target/release/counterfoil --books books.sqlite serve --addr 127.0.0.1:8080
./target/release/counterfoil --remote http://127.0.0.1:8080 balance -M
```

| Method | Path | Body / query |
|---|---|---|
| GET | `/v1/status` | |
| POST | `/v1/commits` | commit request |
| GET | `/v1/entities/{id}` | `?at=COMMIT` |
| GET | `/v1/entities/{id}/history` | `?field=PATH` |
| POST | `/v1/reports/{report}` | query options, e.g. `{"interval": "monthly"}` |
| GET | `/v1/verify` | |

Errors are `{"error": {"code": "invalid" | "not_found" | "conflict" |
"unbalanced" | "internal", ...}}` with status 400, 404, 409 or 500. The server
has no authentication yet: keep it on localhost or behind a proxy.

## Rust SDK

```toml
counterfoil = { path = "../counterfoil" }
```

Write code against the `Books` trait and it runs on the embedded `Store` or
the HTTP `Client`:

```rust,no_run
use counterfoil::{Books, Change, Client, CommitRequest, Kind, Posting, Query, Report, Result, Store, Transaction};

async fn record_lunch(books: &impl Books) -> Result<()> {
    let lunch = Transaction {
        date: "2025-04-03".parse().unwrap(),
        description: "Lunch".into(),
        postings: vec![
            Posting::new("Expenses:Food", Some("INR 500".parse()?)),
            Posting::new("Assets:Bank", None),
        ],
        order: None, status: None, code: None, comment: None, tags: vec![],
    };
    let change = Change::create(Kind::Transaction, &lunch)?;
    books.commit(CommitRequest::new(vec![change]).writer("asha")).await?;
    let balance = books.report(Report::Balance, &Query::default()).await?;
    println!("{balance}");
    Ok(())
}

async fn both() -> Result<()> {
    record_lunch(&Store::open("books.sqlite").await?).await?;
    record_lunch(&Client::new("http://127.0.0.1:8080")).await
}
```

Cargo features: `server` (axum) and `client` (reqwest, plain HTTP) are on by
default; turn them off to embed only the store.

## Not yet built

- Balance assertions, periodic and automated transactions.
- Authentication for the server.

Importing hledger journals is left to scripts: they can send commits through
the CLI, the SDK or the HTTP API.

## License

MIT. See [LICENSE](LICENSE).

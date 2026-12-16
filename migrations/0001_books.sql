-- Source of truth: commits, the versions they wrote, and the id allocators.
-- commits and versions are append-only; triggers reject UPDATE and DELETE.

CREATE TABLE commits (
    id           INTEGER PRIMARY KEY,
    prev_hash    TEXT NOT NULL,
    hash         TEXT NOT NULL UNIQUE,
    writer       TEXT,
    note         TEXT,
    committed_at TEXT NOT NULL
);

CREATE TABLE entities (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL
);

CREATE TABLE posting_ids (
    id INTEGER PRIMARY KEY AUTOINCREMENT
);

CREATE TABLE versions (
    commit_id INTEGER NOT NULL REFERENCES commits (id) DEFERRABLE INITIALLY DEFERRED,
    entity_id INTEGER NOT NULL REFERENCES entities (id),
    kind      TEXT NOT NULL,
    body      TEXT, -- canonical JSON; NULL records a deletion
    PRIMARY KEY (entity_id, commit_id)
);
CREATE INDEX versions_commit_idx ON versions (commit_id);

CREATE TRIGGER commits_no_update BEFORE UPDATE ON commits
BEGIN SELECT RAISE(ABORT, 'commits are append-only'); END;
CREATE TRIGGER commits_no_delete BEFORE DELETE ON commits
BEGIN SELECT RAISE(ABORT, 'commits are append-only'); END;
CREATE TRIGGER versions_no_update BEFORE UPDATE ON versions
BEGIN SELECT RAISE(ABORT, 'versions are append-only'); END;
CREATE TRIGGER versions_no_delete BEFORE DELETE ON versions
BEGIN SELECT RAISE(ABORT, 'versions are append-only'); END;

-- Everything below is derived from versions and can be rebuilt at any time.

CREATE TABLE heads (
    entity_id INTEGER PRIMARY KEY,
    kind      TEXT NOT NULL,
    commit_id INTEGER NOT NULL,
    deleted   INTEGER NOT NULL
);

CREATE TABLE field_changes (
    commit_id INTEGER NOT NULL,
    entity_id INTEGER NOT NULL,
    path      TEXT NOT NULL, -- '' when the whole record was created or deleted
    old_value TEXT,
    new_value TEXT
);
CREATE INDEX field_changes_entity_idx ON field_changes (entity_id, commit_id);

CREATE TABLE accounts (
    id      INTEGER PRIMARY KEY,
    name    TEXT NOT NULL UNIQUE,
    type    TEXT,
    comment TEXT
);

CREATE TABLE commodities (
    id      INTEGER PRIMARY KEY,
    symbol  TEXT NOT NULL UNIQUE,
    comment TEXT
);

CREATE TABLE prices (
    id              INTEGER PRIMARY KEY,
    date            TEXT NOT NULL,
    commodity       TEXT NOT NULL,
    quantity        TEXT NOT NULL,
    quote_commodity TEXT NOT NULL
);
CREATE INDEX prices_date_idx ON prices (date);

CREATE TABLE transactions (
    id          INTEGER PRIMARY KEY,
    date        TEXT NOT NULL,
    order_key   TEXT NOT NULL,
    status      TEXT,
    code        TEXT,
    description TEXT NOT NULL,
    comment     TEXT
);
CREATE INDEX transactions_order_idx ON transactions (date, order_key, id);

CREATE TABLE postings (
    id             INTEGER PRIMARY KEY,
    transaction_id INTEGER NOT NULL,
    idx            INTEGER NOT NULL,
    account        TEXT NOT NULL,
    quantity       TEXT NOT NULL,
    commodity      TEXT NOT NULL,
    inferred       INTEGER NOT NULL,
    cost_quantity  TEXT, -- signed total cost
    cost_commodity TEXT,
    status         TEXT,
    comment        TEXT
);
CREATE INDEX postings_transaction_idx ON postings (transaction_id, idx);
CREATE INDEX postings_account_idx ON postings (account);

CREATE TABLE tags (
    transaction_id INTEGER NOT NULL,
    posting_id     INTEGER, -- NULL for a transaction-level tag
    idx            INTEGER NOT NULL,
    name           TEXT NOT NULL,
    value          TEXT
);
CREATE INDEX tags_transaction_idx ON tags (transaction_id);
CREATE INDEX tags_name_idx ON tags (name, value);

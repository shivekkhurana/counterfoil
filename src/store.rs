//! The books on SQLite. Every write is one commit: an append-only row in
//! `commits` plus one row in `versions` per changed record, chained by hash.
//! Everything else (current records, field history) is derived from those
//! rows inside the same transaction and can be rebuilt with [`Store::rebuild`].

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use chrono::{NaiveDate, SecondsFormat, Utc};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqliteConnection, SqlitePool};

use crate::balance::resolve;
use crate::diff::{diff, flatten};
use crate::error::{Error, Result};
use crate::model::{
    Account, Change, CommitId, CommitInfo, CommitRequest, CommitResult, Commodity, EntityId,
    EntityVersion, EntityView, HistoryEntry, Kind, PostingId, Price, Query, Report, Summary, Tag,
    Transaction, VerifyResult, validate_account_name, validate_commodity,
};
use crate::order::key_between;

/// A set of books in one SQLite file. Cheap to clone; share one per process.
#[derive(Clone, Debug)]
pub struct Store {
    pool: SqlitePool,
}

/// What a change resolved to before it is written.
struct Planned {
    id: EntityId,
    kind: Kind,
    version: Option<CommitId>,
    previous: Option<Value>,
    next: Option<Value>,
}

impl Store {
    /// Open (or create) the books at `path` and apply migrations.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(10))
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .with_regexp();
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn status(&self) -> Result<Summary> {
        let mut conn = self.pool.acquire().await?;
        let head = latest_commit(&mut conn).await?;
        let row = sqlx::query(
            "SELECT (SELECT count(*) FROM commits) AS commits, \
                    (SELECT count(*) FROM accounts) AS accounts, \
                    (SELECT count(*) FROM commodities) AS commodities, \
                    (SELECT count(*) FROM prices) AS prices, \
                    (SELECT count(*) FROM transactions) AS transactions, \
                    (SELECT count(*) FROM postings) AS postings",
        )
        .fetch_one(&mut *conn)
        .await?;
        Ok(Summary {
            head,
            commits: row.try_get("commits")?,
            accounts: row.try_get("accounts")?,
            commodities: row.try_get("commodities")?,
            prices: row.try_get("prices")?,
            transactions: row.try_get("transactions")?,
            postings: row.try_get("postings")?,
        })
    }

    /// Apply every change in `request` atomically as one commit. Changes that
    /// leave a record as it was are skipped; if all are, nothing is written.
    pub async fn commit(&self, request: CommitRequest) -> Result<CommitResult> {
        if request.changes.is_empty() {
            return Err(Error::invalid("a commit needs at least one change"));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let head = latest_commit(&mut tx).await?;
        let (prev_hash, commit_id) = match &head {
            Some(head) => (head.hash.clone(), head.id + 1),
            None => ("0".to_owned(), 1),
        };
        if let Some(expected) = &request.expect_head
            && *expected != prev_hash
        {
            return Err(Error::Conflict {
                id: None,
                expected: expected.clone(),
                current: prev_hash,
            });
        }

        let mut touched = HashSet::new();
        let mut written = Vec::new();
        let mut entities = Vec::new();
        for change in request.changes {
            let planned = plan(&mut tx, change).await?;
            if !touched.insert(planned.id) {
                return Err(Error::invalid(format!(
                    "entity {} is changed more than once in one commit",
                    planned.id
                )));
            }
            if planned.previous == planned.next {
                entities.push(EntityVersion {
                    id: planned.id,
                    kind: planned.kind,
                    version: planned.version.expect("existing record"),
                    deleted: false,
                });
                continue;
            }
            let body = planned.next.as_ref().map(canonical);
            sqlx::query(
                "INSERT INTO versions (commit_id, entity_id, kind, body) VALUES (?1, ?2, ?3, ?4)",
            )
            .bind(commit_id)
            .bind(planned.id)
            .bind(planned.kind.as_str())
            .bind(&body)
            .execute(&mut *tx)
            .await?;
            record_version(
                &mut tx,
                commit_id,
                planned.id,
                planned.kind,
                planned.previous.as_ref(),
                planned.next.as_ref(),
            )
            .await?;
            written.push((planned.id, planned.kind, body));
            entities.push(EntityVersion {
                id: planned.id,
                kind: planned.kind,
                version: commit_id,
                deleted: planned.next.is_none(),
            });
        }
        if written.is_empty() {
            tx.rollback().await?;
            return Ok(CommitResult {
                commit: None,
                entities,
            });
        }

        let committed_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let hash = commit_hash(
            &prev_hash,
            commit_id,
            request.writer.as_deref(),
            request.note.as_deref(),
            &committed_at,
            &mut written,
        );
        sqlx::query(
            "INSERT INTO commits (id, prev_hash, hash, writer, note, committed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(commit_id)
        .bind(&prev_hash)
        .bind(&hash)
        .bind(&request.writer)
        .bind(&request.note)
        .bind(&committed_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(CommitResult {
            commit: Some(CommitInfo {
                id: commit_id,
                hash,
                writer: request.writer,
                note: request.note,
                committed_at,
            }),
            entities,
        })
    }

    /// A record as it is now, or as it was right after commit `at`.
    pub async fn entity(&self, id: EntityId, at: Option<CommitId>) -> Result<EntityView> {
        let row = match at {
            Some(at) => {
                sqlx::query(
                    "SELECT kind, commit_id, body FROM versions \
                     WHERE entity_id = ?1 AND commit_id <= ?2 \
                     ORDER BY commit_id DESC LIMIT 1",
                )
                .bind(id)
                .bind(at)
                .fetch_optional(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    "SELECT h.kind, h.commit_id, v.body FROM heads h \
                     JOIN versions v ON v.entity_id = h.entity_id AND v.commit_id = h.commit_id \
                     WHERE h.entity_id = ?1",
                )
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
            }
        }
        .ok_or(Error::NotFound { id })?;
        let body = parse_body(row.try_get("body")?)?;
        Ok(EntityView {
            id,
            kind: row.try_get::<String, _>("kind")?.parse()?,
            version: row.try_get("commit_id")?,
            deleted: body.is_none(),
            body: body.unwrap_or(Value::Null),
        })
    }

    /// Who changed what on a record, oldest first. With `field`, only changes
    /// to that field (or anything under it, e.g. `postings[12]`).
    pub async fn history(&self, id: EntityId, field: Option<&str>) -> Result<Vec<HistoryEntry>> {
        let exists = sqlx::query("SELECT 1 FROM entities WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        if exists.is_none() {
            return Err(Error::NotFound { id });
        }
        let rows = sqlx::query(
            "SELECT f.commit_id, c.hash, c.writer, c.note, c.committed_at, \
                    f.path, f.old_value, f.new_value \
             FROM field_changes f JOIN commits c ON c.id = f.commit_id \
             WHERE f.entity_id = ?1 ORDER BY f.commit_id, f.rowid",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        let mut entries = Vec::new();
        for row in rows {
            let mut path: String = row.try_get("path")?;
            let mut old = parse_body(row.try_get("old_value")?)?;
            let mut new = parse_body(row.try_get("new_value")?)?;
            if let Some(field) = field {
                if path.is_empty() {
                    old = old.and_then(|body| extract(&body, field));
                    new = new.and_then(|body| extract(&body, field));
                    if old.is_none() && new.is_none() {
                        continue;
                    }
                    path = field.to_owned();
                } else if !is_under(&path, field) {
                    continue;
                }
            }
            entries.push(HistoryEntry {
                commit: row.try_get("commit_id")?,
                hash: row.try_get("hash")?,
                writer: row.try_get("writer")?,
                note: row.try_get("note")?,
                committed_at: row.try_get("committed_at")?,
                path,
                old,
                new,
            });
        }
        Ok(entries)
    }

    pub async fn report(&self, report: Report, query: &Query) -> Result<Value> {
        crate::reports::run(self, report, query).await
    }

    /// Recompute every commit hash and check the chain is unbroken.
    pub async fn verify(&self) -> Result<VerifyResult> {
        let mut conn = self.pool.acquire().await?;
        let mut expected_prev = "0".to_owned();
        let mut last_id = 0;
        let mut checked = 0;
        loop {
            let commits = sqlx::query(
                "SELECT id, prev_hash, hash, writer, note, committed_at FROM commits \
                 WHERE id > ?1 ORDER BY id LIMIT 1000",
            )
            .bind(last_id)
            .fetch_all(&mut *conn)
            .await?;
            if commits.is_empty() {
                break;
            }
            for commit in commits {
                let id: CommitId = commit.try_get("id")?;
                let mut versions =
                    sqlx::query("SELECT entity_id, kind, body FROM versions WHERE commit_id = ?1")
                        .bind(id)
                        .fetch_all(&mut *conn)
                        .await?
                        .into_iter()
                        .map(|row| {
                            Ok((
                                row.try_get("entity_id")?,
                                row.try_get::<String, _>("kind")?.parse()?,
                                row.try_get("body")?,
                            ))
                        })
                        .collect::<Result<Vec<_>>>()?;
                let prev_hash: String = commit.try_get("prev_hash")?;
                let hash = commit_hash(
                    &prev_hash,
                    id,
                    commit.try_get::<Option<String>, _>("writer")?.as_deref(),
                    commit.try_get::<Option<String>, _>("note")?.as_deref(),
                    &commit.try_get::<String, _>("committed_at")?,
                    &mut versions,
                );
                let stored: String = commit.try_get("hash")?;
                if prev_hash != expected_prev || hash != stored {
                    return Ok(VerifyResult {
                        ok: false,
                        commits: checked,
                        first_bad_commit: Some(id),
                    });
                }
                expected_prev = stored;
                last_id = id;
                checked += 1;
            }
        }
        Ok(VerifyResult {
            ok: true,
            commits: checked,
            first_bad_commit: None,
        })
    }

    /// Throw away every derived table and rebuild it from `versions`.
    /// Returns the number of versions replayed.
    pub async fn rebuild(&self) -> Result<i64> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for sql in [
            "DELETE FROM heads",
            "DELETE FROM field_changes",
            "DELETE FROM accounts",
            "DELETE FROM commodities",
            "DELETE FROM prices",
            "DELETE FROM transactions",
            "DELETE FROM postings",
            "DELETE FROM tags",
        ] {
            sqlx::query(sql).execute(&mut *tx).await?;
        }
        let (mut last_commit, mut last_entity, mut replayed) = (0_i64, 0_i64, 0_i64);
        loop {
            let rows = sqlx::query(
                "SELECT commit_id, entity_id, kind, body FROM versions \
                 WHERE (commit_id, entity_id) > (?1, ?2) \
                 ORDER BY commit_id, entity_id LIMIT 5000",
            )
            .bind(last_commit)
            .bind(last_entity)
            .fetch_all(&mut *tx)
            .await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                let commit_id: CommitId = row.try_get("commit_id")?;
                let entity_id: EntityId = row.try_get("entity_id")?;
                let kind: Kind = row.try_get::<String, _>("kind")?.parse()?;
                let next = parse_body(row.try_get("body")?)?;
                let previous = current_body(&mut tx, entity_id).await?;
                record_version(
                    &mut tx,
                    commit_id,
                    entity_id,
                    kind,
                    previous.as_ref(),
                    next.as_ref(),
                )
                .await?;
                (last_commit, last_entity) = (commit_id, entity_id);
                replayed += 1;
            }
        }
        tx.commit().await?;
        Ok(replayed)
    }
}

// ---------------------------------------------------------------------------
// Planning a change
// ---------------------------------------------------------------------------

async fn plan(conn: &mut SqliteConnection, change: Change) -> Result<Planned> {
    match change {
        Change::Put {
            id: None,
            kind,
            expect_version,
            body,
        } => {
            if expect_version.is_some() {
                return Err(Error::invalid(
                    "expect_version is only allowed when updating an existing record",
                ));
            }
            let id: EntityId = sqlx::query("INSERT INTO entities (kind) VALUES (?1) RETURNING id")
                .bind(kind.as_str())
                .fetch_one(&mut *conn)
                .await?
                .try_get("id")?;
            let next = normalize(conn, id, kind, body, None).await?;
            Ok(Planned {
                id,
                kind,
                version: None,
                previous: None,
                next: Some(next),
            })
        }
        Change::Put {
            id: Some(id),
            kind,
            expect_version,
            body,
        } => {
            let expect = expect_version.ok_or_else(|| {
                Error::invalid(format!("updating entity {id} requires expect_version"))
            })?;
            let (current_kind, previous) = live_head(conn, id, expect).await?;
            if current_kind != kind {
                return Err(Error::invalid(format!(
                    "entity {id} is a {}, not a {}",
                    current_kind.as_str(),
                    kind.as_str()
                )));
            }
            let next = normalize(conn, id, kind, body, Some(&previous)).await?;
            Ok(Planned {
                id,
                kind,
                version: Some(expect),
                previous: Some(previous),
                next: Some(next),
            })
        }
        Change::Delete { id, expect_version } => {
            let (kind, previous) = live_head(conn, id, expect_version).await?;
            Ok(Planned {
                id,
                kind,
                version: Some(expect_version),
                previous: Some(previous),
                next: None,
            })
        }
        Change::Move {
            id,
            expect_version,
            after,
            before,
        } => {
            let (kind, previous) = live_head(conn, id, expect_version).await?;
            if kind != Kind::Transaction {
                return Err(Error::invalid("only transactions can be moved"));
            }
            let next = move_transaction(conn, id, &previous, after, before).await?;
            Ok(Planned {
                id,
                kind,
                version: Some(expect_version),
                previous: Some(previous),
                next: Some(next),
            })
        }
    }
}

/// The live record `id`, checking the caller saw its latest version.
async fn live_head(
    conn: &mut SqliteConnection,
    id: EntityId,
    expect: CommitId,
) -> Result<(Kind, Value)> {
    let head = sqlx::query("SELECT kind, commit_id, deleted FROM heads WHERE entity_id = ?1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(Error::NotFound { id })?;
    let current: CommitId = head.try_get("commit_id")?;
    if current != expect {
        return Err(Error::Conflict {
            id: Some(id),
            expected: expect.to_string(),
            current: current.to_string(),
        });
    }
    if head.try_get::<i64, _>("deleted")? != 0 {
        return Err(Error::invalid(format!("entity {id} was deleted")));
    }
    let body = current_body(conn, id)
        .await?
        .ok_or_else(|| Error::internal(format!("entity {id} has no current body")))?;
    Ok((head.try_get::<String, _>("kind")?.parse()?, body))
}

async fn current_body(conn: &mut SqliteConnection, id: EntityId) -> Result<Option<Value>> {
    let row = sqlx::query(
        "SELECT v.body FROM heads h \
         JOIN versions v ON v.entity_id = h.entity_id AND v.commit_id = h.commit_id \
         WHERE h.entity_id = ?1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some(row) => parse_body(row.try_get("body")?),
        None => Ok(None),
    }
}

/// Validate a record and fill in the fields the server owns.
async fn normalize(
    conn: &mut SqliteConnection,
    id: EntityId,
    kind: Kind,
    body: Value,
    previous: Option<&Value>,
) -> Result<Value> {
    match kind {
        Kind::Account => {
            let account: Account = parse_record(kind, body)?;
            validate_account_name(&account.name)?;
            ensure_unique(
                conn,
                "SELECT id FROM accounts WHERE name = ?1 AND id != ?2",
                &account.name,
                id,
            )
            .await?;
            to_value(&account)
        }
        Kind::Commodity => {
            let commodity: Commodity = parse_record(kind, body)?;
            validate_commodity(&commodity.symbol)?;
            ensure_unique(
                conn,
                "SELECT id FROM commodities WHERE symbol = ?1 AND id != ?2",
                &commodity.symbol,
                id,
            )
            .await?;
            to_value(&commodity)
        }
        Kind::Price => {
            let price: Price = parse_record(kind, body)?;
            validate_commodity(&price.commodity)?;
            if price.commodity == price.price.commodity {
                return Err(Error::invalid(
                    "a price must be quoted in another commodity",
                ));
            }
            if price.price.quantity <= rust_decimal::Decimal::ZERO {
                return Err(Error::invalid("a price must be positive"));
            }
            to_value(&price)
        }
        Kind::Transaction => normalize_transaction(conn, id, body, previous).await,
    }
}

async fn normalize_transaction(
    conn: &mut SqliteConnection,
    id: EntityId,
    body: Value,
    previous: Option<&Value>,
) -> Result<Value> {
    let mut transaction: Transaction = parse_record(Kind::Transaction, body)?;
    let previous = previous
        .map(|body| serde_json::from_value::<Transaction>(body.clone()))
        .transpose()
        .map_err(Error::internal)?;
    let known = previous
        .iter()
        .flat_map(|previous| previous.postings.iter().filter_map(|posting| posting.id))
        .collect::<HashSet<_>>();

    validate_tags(&transaction.tags)?;
    let mut seen = HashSet::new();
    for posting in &mut transaction.postings {
        validate_account_name(&posting.account)?;
        validate_tags(&posting.tags)?;
        let posting_id = match posting.id {
            Some(posting_id) if known.contains(&posting_id) => posting_id,
            Some(posting_id) => {
                return Err(Error::invalid(format!(
                    "posting {posting_id} does not belong to transaction {id}"
                )));
            }
            None => allocate_posting_id(conn).await?,
        };
        if !seen.insert(posting_id) {
            return Err(Error::invalid(format!(
                "posting {posting_id} appears twice"
            )));
        }
        posting.id = Some(posting_id);
    }
    resolve(&transaction)?;

    let previous_order = previous
        .as_ref()
        .and_then(|previous| previous.order.clone());
    if transaction.order.is_some() && transaction.order != previous_order {
        return Err(Error::invalid(
            "order is assigned by the server; use a move change to reorder",
        ));
    }
    transaction.order = match previous {
        Some(previous) if previous.date == transaction.date => previous_order,
        _ => Some(append_key(conn, transaction.date, id).await?),
    };
    to_value(&transaction)
}

async fn move_transaction(
    conn: &mut SqliteConnection,
    id: EntityId,
    previous: &Value,
    after: Option<EntityId>,
    before: Option<EntityId>,
) -> Result<Value> {
    let mut transaction: Transaction =
        serde_json::from_value(previous.clone()).map_err(Error::internal)?;
    let key = transaction
        .order
        .clone()
        .expect("stored transactions have an order");
    let (anchor, place_after) = match (after, before) {
        (Some(anchor), None) => (anchor, true),
        (None, Some(anchor)) => (anchor, false),
        _ => {
            return Err(Error::invalid(
                "a move needs exactly one of after or before",
            ));
        }
    };
    if anchor == id {
        return Err(Error::invalid(
            "a transaction cannot move relative to itself",
        ));
    }
    let row = sqlx::query("SELECT date, order_key FROM transactions WHERE id = ?1")
        .bind(anchor)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| Error::invalid(format!("anchor {anchor} is not a live transaction")))?;
    let anchor_date: NaiveDate = parse_date(&row.try_get::<String, _>("date")?)?;
    let anchor_key: String = row.try_get("order_key")?;
    if anchor_date != transaction.date {
        return Err(Error::invalid(
            "transactions can only move within their date; change the date first",
        ));
    }
    // The transaction on the other side of the gap we are moving into.
    let sql = if place_after {
        "SELECT order_key FROM transactions WHERE date = ?1 AND id != ?2 \
         AND (order_key, id) > (?3, ?4) ORDER BY order_key, id LIMIT 1"
    } else {
        "SELECT order_key FROM transactions WHERE date = ?1 AND id != ?2 \
         AND (order_key, id) < (?3, ?4) ORDER BY order_key DESC, id DESC LIMIT 1"
    };
    let neighbour: Option<String> = sqlx::query(sql)
        .bind(transaction.date.to_string())
        .bind(id)
        .bind(&anchor_key)
        .bind(anchor)
        .fetch_optional(&mut *conn)
        .await?
        .map(|row| row.try_get("order_key"))
        .transpose()?;
    let (low, high) = if place_after {
        (Some(anchor_key), neighbour)
    } else {
        (neighbour, Some(anchor_key))
    };
    let in_place = low.as_deref().is_none_or(|low| low < key.as_str())
        && high.as_deref().is_none_or(|high| key.as_str() < high);
    if !in_place {
        transaction.order = Some(key_between(low.as_deref(), high.as_deref())?);
    }
    to_value(&transaction)
}

async fn append_key(conn: &mut SqliteConnection, date: NaiveDate, id: EntityId) -> Result<String> {
    let last: Option<String> =
        sqlx::query("SELECT max(order_key) AS last FROM transactions WHERE date = ?1 AND id != ?2")
            .bind(date.to_string())
            .bind(id)
            .fetch_one(&mut *conn)
            .await?
            .try_get("last")?;
    key_between(last.as_deref(), None)
}

async fn allocate_posting_id(conn: &mut SqliteConnection) -> Result<PostingId> {
    Ok(
        sqlx::query("INSERT INTO posting_ids DEFAULT VALUES RETURNING id")
            .fetch_one(&mut *conn)
            .await?
            .try_get("id")?,
    )
}

async fn ensure_unique(
    conn: &mut SqliteConnection,
    sql: &'static str,
    value: &str,
    id: EntityId,
) -> Result<()> {
    let clash = sqlx::query(sql)
        .bind(value)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    match clash {
        Some(row) => Err(Error::invalid(format!(
            "{value:?} already exists as entity {}",
            row.try_get::<i64, _>("id")?
        ))),
        None => Ok(()),
    }
}

fn validate_tags(tags: &[Tag]) -> Result<()> {
    let mut names = HashSet::new();
    for tag in tags {
        if tag.name.is_empty() || tag.name.contains(|c: char| c.is_whitespace() || c == ':') {
            return Err(Error::invalid(format!("invalid tag name {:?}", tag.name)));
        }
        if !names.insert(tag.name.as_str()) {
            return Err(Error::invalid(format!("tag {:?} appears twice", tag.name)));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Derived tables
// ---------------------------------------------------------------------------

/// Update every derived table for one written version.
async fn record_version(
    conn: &mut SqliteConnection,
    commit_id: CommitId,
    id: EntityId,
    kind: Kind,
    previous: Option<&Value>,
    next: Option<&Value>,
) -> Result<()> {
    project(conn, id, kind, next).await?;
    sqlx::query(
        "INSERT INTO heads (entity_id, kind, commit_id, deleted) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (entity_id) DO UPDATE SET commit_id = excluded.commit_id, \
         deleted = excluded.deleted",
    )
    .bind(id)
    .bind(kind.as_str())
    .bind(commit_id)
    .bind(next.is_none())
    .execute(&mut *conn)
    .await?;
    for change in diff(previous, next) {
        sqlx::query(
            "INSERT INTO field_changes (commit_id, entity_id, path, old_value, new_value) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(commit_id)
        .bind(id)
        .bind(&change.path)
        .bind(change.old.as_ref().map(canonical))
        .bind(change.new.as_ref().map(canonical))
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Replace the current-state rows for one record.
async fn project(
    conn: &mut SqliteConnection,
    id: EntityId,
    kind: Kind,
    body: Option<&Value>,
) -> Result<()> {
    let tables: &[&'static str] = match kind {
        Kind::Account => &["DELETE FROM accounts WHERE id = ?1"],
        Kind::Commodity => &["DELETE FROM commodities WHERE id = ?1"],
        Kind::Price => &["DELETE FROM prices WHERE id = ?1"],
        Kind::Transaction => &[
            "DELETE FROM transactions WHERE id = ?1",
            "DELETE FROM postings WHERE transaction_id = ?1",
            "DELETE FROM tags WHERE transaction_id = ?1",
        ],
    };
    for sql in tables {
        sqlx::query(*sql).bind(id).execute(&mut *conn).await?;
    }
    let Some(body) = body else {
        return Ok(());
    };
    match kind {
        Kind::Account => {
            let account: Account = stored(body)?;
            sqlx::query("INSERT INTO accounts (id, name, type, comment) VALUES (?1, ?2, ?3, ?4)")
                .bind(id)
                .bind(&account.name)
                .bind(account.account_type.map(|t| t.as_str()))
                .bind(&account.comment)
                .execute(&mut *conn)
                .await?;
        }
        Kind::Commodity => {
            let commodity: Commodity = stored(body)?;
            sqlx::query("INSERT INTO commodities (id, symbol, comment) VALUES (?1, ?2, ?3)")
                .bind(id)
                .bind(&commodity.symbol)
                .bind(&commodity.comment)
                .execute(&mut *conn)
                .await?;
        }
        Kind::Price => {
            let price: Price = stored(body)?;
            sqlx::query(
                "INSERT INTO prices (id, date, commodity, quantity, quote_commodity) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(id)
            .bind(price.date.to_string())
            .bind(&price.commodity)
            .bind(price.price.quantity.to_string())
            .bind(&price.price.commodity)
            .execute(&mut *conn)
            .await?;
        }
        Kind::Transaction => {
            let transaction: Transaction = stored(body)?;
            let resolved = resolve(&transaction)?;
            sqlx::query(
                "INSERT INTO transactions (id, date, order_key, status, code, description, comment) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .bind(id)
            .bind(transaction.date.to_string())
            .bind(&transaction.order)
            .bind(transaction.status.map(|s| s.as_str()))
            .bind(&transaction.code)
            .bind(&transaction.description)
            .bind(&transaction.comment)
            .execute(&mut *conn)
            .await?;
            insert_tags(conn, id, None, &transaction.tags).await?;
            for (index, (posting, resolved)) in
                transaction.postings.iter().zip(resolved).enumerate()
            {
                let posting_id = posting.id.expect("stored postings have ids");
                sqlx::query(
                    "INSERT INTO postings (id, transaction_id, idx, account, quantity, commodity, \
                     inferred, cost_quantity, cost_commodity, status, comment) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )
                .bind(posting_id)
                .bind(id)
                .bind(index as i64)
                .bind(&posting.account)
                .bind(resolved.amount.quantity.to_string())
                .bind(&resolved.amount.commodity)
                .bind(resolved.inferred)
                .bind(resolved.cost.as_ref().map(|cost| cost.quantity.to_string()))
                .bind(resolved.cost.as_ref().map(|cost| cost.commodity.clone()))
                .bind(posting.status.map(|s| s.as_str()))
                .bind(&posting.comment)
                .execute(&mut *conn)
                .await?;
                insert_tags(conn, id, Some(posting_id), &posting.tags).await?;
            }
        }
    }
    Ok(())
}

async fn insert_tags(
    conn: &mut SqliteConnection,
    transaction_id: EntityId,
    posting_id: Option<PostingId>,
    tags: &[Tag],
) -> Result<()> {
    for (index, tag) in tags.iter().enumerate() {
        sqlx::query(
            "INSERT INTO tags (transaction_id, posting_id, idx, name, value) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(transaction_id)
        .bind(posting_id)
        .bind(index as i64)
        .bind(&tag.name)
        .bind(&tag.value)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn latest_commit(conn: &mut SqliteConnection) -> Result<Option<CommitInfo>> {
    let row = sqlx::query(
        "SELECT id, hash, writer, note, committed_at FROM commits ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|row| {
        Ok(CommitInfo {
            id: row.try_get("id")?,
            hash: row.try_get("hash")?,
            writer: row.try_get("writer")?,
            note: row.try_get("note")?,
            committed_at: row.try_get("committed_at")?,
        })
    })
    .transpose()
}

/// The hash of one commit, chained to the previous commit's hash. Versions
/// are hashed in entity order so the hash can be recomputed from the table.
fn commit_hash(
    prev_hash: &str,
    id: CommitId,
    writer: Option<&str>,
    note: Option<&str>,
    committed_at: &str,
    versions: &mut [(EntityId, Kind, Option<String>)],
) -> String {
    versions.sort_by_key(|(entity, _, _)| *entity);
    let content = json!({
        "id": id,
        "prev_hash": prev_hash,
        "writer": writer,
        "note": note,
        "committed_at": committed_at,
        "versions": versions
            .iter()
            .map(|(entity, kind, body)| json!({"entity": entity, "kind": kind.as_str(), "body": body}))
            .collect::<Vec<_>>(),
    });
    format!("{:x}", Sha256::digest(canonical(&content).as_bytes()))
}

/// JSON with sorted keys and no whitespace: the stored and hashed form.
fn canonical(value: &Value) -> String {
    serde_json::to_string(value).expect("JSON values serialize")
}

fn parse_body(text: Option<String>) -> Result<Option<Value>> {
    text.map(|text| serde_json::from_str(&text).map_err(Error::internal))
        .transpose()
}

fn parse_record<T: DeserializeOwned>(kind: Kind, body: Value) -> Result<T> {
    serde_json::from_value(body)
        .map_err(|error| Error::invalid(format!("invalid {} record: {error}", kind.as_str())))
}

fn stored<T: DeserializeOwned>(body: &Value) -> Result<T> {
    serde_json::from_value(body.clone()).map_err(Error::internal)
}

fn to_value(record: &impl serde::Serialize) -> Result<Value> {
    serde_json::to_value(record).map_err(Error::internal)
}

pub(crate) fn parse_date(raw: &str) -> Result<NaiveDate> {
    raw.parse()
        .map_err(|_| Error::internal(format!("invalid stored date {raw:?}")))
}

fn is_under(path: &str, field: &str) -> bool {
    path == field
        || path
            .strip_prefix(field)
            .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
}

/// The value of `field` inside a whole record, for history of created or
/// deleted records.
fn extract(body: &Value, field: &str) -> Option<Value> {
    let flat = flatten(body);
    if let Some(value) = flat.get(field) {
        return Some(value.clone());
    }
    let nested = flat
        .into_iter()
        .filter(|(path, _)| is_under(path, field))
        .collect::<serde_json::Map<_, _>>();
    (!nested.is_empty()).then_some(Value::Object(nested))
}

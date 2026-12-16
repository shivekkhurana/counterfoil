use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use counterfoil::{
    Account, AccountType, Books, Change, Client, CommitRequest, CommitResult, EntityId, Error,
    Interval, Kind, Posting, Price, Query, Report, Store, Tag, Transaction,
};
use serde_json::{Value, json};

fn temp_books(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "counterfoil-test-{}-{}-{name}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("books.sqlite")
}

fn date(raw: &str) -> chrono::NaiveDate {
    raw.parse().unwrap()
}

fn transaction(day: &str, description: &str, postings: &[(&str, Option<&str>)]) -> Transaction {
    Transaction {
        date: date(day),
        order: None,
        status: None,
        code: None,
        description: description.into(),
        comment: None,
        tags: Vec::new(),
        postings: postings
            .iter()
            .map(|(account, amount)| Posting::new(*account, amount.map(|a| a.parse().unwrap())))
            .collect(),
    }
}

async fn commit(books: &impl Books, writer: &str, changes: Vec<Change>) -> CommitResult {
    books
        .commit(CommitRequest::new(changes).writer(writer))
        .await
        .unwrap()
}

async fn create(books: &impl Books, kind: Kind, body: &impl serde::Serialize) -> (EntityId, i64) {
    let result = commit(books, "setup", vec![Change::create(kind, body).unwrap()]).await;
    (result.entities[0].id, result.entities[0].version)
}

async fn print_ids(books: &impl Books) -> Vec<i64> {
    let report = books
        .report(Report::Print, &Query::default())
        .await
        .unwrap();
    report["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_i64().unwrap())
        .collect()
}

/// The same scenario runs against the embedded store and over HTTP.
async fn scenario(books: &impl Books) {
    // Field-level history: rename an account, see who did it.
    let (cash, v1) = create(
        books,
        Kind::Account,
        &Account {
            name: "Assets:Cash".into(),
            account_type: Some(AccountType::Cash),
            comment: None,
        },
    )
    .await;
    let renamed = Account {
        name: "Assets:Wallet".into(),
        account_type: Some(AccountType::Cash),
        comment: Some("pocket money".into()),
    };
    let result = commit(
        books,
        "asha",
        vec![Change::update(cash, v1, Kind::Account, &renamed).unwrap()],
    )
    .await;
    let v2 = result.entities[0].version;
    let history = books.history(cash, Some("name")).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].writer.as_deref(), Some("setup"));
    assert_eq!(history[1].writer.as_deref(), Some("asha"));
    assert_eq!(history[1].old, Some(json!("Assets:Cash")));
    assert_eq!(history[1].new, Some(json!("Assets:Wallet")));
    let all = books.history(cash, None).await.unwrap();
    let paths = all.iter().map(|e| e.path.as_str()).collect::<Vec<_>>();
    assert_eq!(paths, ["", "comment", "name"], "one commit, two fields");
    assert_eq!(all[1].commit, all[2].commit);

    // Stale versions are rejected with a typed conflict.
    let stale = books
        .commit(CommitRequest::new(vec![
            Change::update(cash, v1, Kind::Account, &renamed).unwrap(),
        ]))
        .await
        .unwrap_err();
    assert_eq!(
        stale,
        Error::Conflict {
            id: Some(cash),
            expected: v1.to_string(),
            current: v2.to_string()
        }
    );

    // Unbalanced transactions are rejected and nothing is written.
    let before = books.status().await.unwrap().commits;
    let unbalanced = transaction(
        "2025-01-05",
        "oops",
        &[
            ("Expenses:Food", Some("INR 500")),
            ("Assets:Wallet", Some("INR -400")),
        ],
    );
    let error = books
        .commit(CommitRequest::new(vec![
            Change::create(Kind::Transaction, &unbalanced).unwrap(),
        ]))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Unbalanced { .. }), "{error:?}");
    assert_eq!(books.status().await.unwrap().commits, before);

    // Three transactions on one day, appended in order.
    let mut ids = Vec::new();
    for (name, amount) in [
        ("first", "INR 100"),
        ("second", "INR 200"),
        ("third", "INR 300"),
    ] {
        let mut t = transaction(
            "2025-01-10",
            name,
            &[("Expenses:Food", Some(amount)), ("Assets:Wallet", None)],
        );
        t.tags = vec![Tag {
            name: "meal".into(),
            value: Some(name.into()),
        }];
        ids.push(create(books, Kind::Transaction, &t).await);
    }
    assert_eq!(print_ids(books).await, [ids[0].0, ids[1].0, ids[2].0]);

    // Move the third before the first: only the third gets a new version.
    let moved = commit(
        books,
        "asha",
        vec![Change::move_before(ids[2].0, ids[2].1, ids[0].0)],
    )
    .await;
    assert_eq!(moved.entities[0].id, ids[2].0);
    assert_eq!(print_ids(books).await, [ids[2].0, ids[0].0, ids[1].0]);
    assert_eq!(
        books.entity(ids[0].0, None).await.unwrap().version,
        ids[0].1
    );
    let order_history = books.history(ids[2].0, Some("order")).await.unwrap();
    assert_eq!(
        order_history.last().unwrap().writer.as_deref(),
        Some("asha")
    );
    // Moving it to where it already is writes nothing.
    let noop = commit(
        books,
        "asha",
        vec![Change::move_before(
            ids[2].0,
            moved.entities[0].version,
            ids[0].0,
        )],
    )
    .await;
    assert!(noop.commit.is_none());

    // Edit two fields of one transaction, keeping posting ids.
    let view = books.entity(ids[0].0, None).await.unwrap();
    let mut first: Transaction = serde_json::from_value(view.body).unwrap();
    first.description = "first (corrected)".into();
    first.postings[0].amount = Some("INR 150".parse().unwrap());
    commit(
        books,
        "ravi",
        vec![Change::update(ids[0].0, view.version, Kind::Transaction, &first).unwrap()],
    )
    .await;
    let posting = first.postings[0].id.unwrap();
    let changes = books.history(ids[0].0, None).await.unwrap();
    let last_commit = changes.last().unwrap().commit;
    let paths = changes
        .iter()
        .filter(|entry| entry.commit == last_commit)
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        [
            "description".to_owned(),
            format!("postings[{posting}].amount.quantity")
        ]
    );

    // Reports: the inferred posting balances; register runs a total.
    let balance = books
        .report(
            Report::Balance,
            &Query {
                depth: Some(1),
                ..Query::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        balance["rows"],
        json!([
            {"account": "Assets", "depth": 1, "type": "asset",
             "amounts": [[{"quantity": "-650", "commodity": "INR"}]]},
            {"account": "Expenses", "depth": 1, "type": "expense",
             "amounts": [[{"quantity": "650", "commodity": "INR"}]]}
        ])
    );
    assert_eq!(balance["total"], json!([[]]));
    let register = books
        .report(
            Report::Register,
            &Query {
                account: vec!["food".into()],
                ..Query::default()
            },
        )
        .await
        .unwrap();
    let totals = register["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["total"][0]["quantity"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(totals, ["300", "450", "650"]);
    let tagged = books
        .report(
            Report::Print,
            &Query {
                tag: vec!["meal=second".into()],
                ..Query::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(tagged["transactions"].as_array().unwrap().len(), 1);
    let rejected = books
        .report(
            Report::Accounts,
            &Query {
                cost: true,
                ..Query::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(rejected, Error::Invalid { .. }));

    // Delete keeps history and earlier versions.
    let current = books.entity(ids[1].0, None).await.unwrap();
    let deleted = commit(
        books,
        "ravi",
        vec![Change::delete(ids[1].0, current.version)],
    )
    .await;
    let view = books.entity(ids[1].0, None).await.unwrap();
    assert!(view.deleted);
    assert_eq!(view.body, Value::Null);
    let earlier = books
        .entity(ids[1].0, Some(deleted.commit.unwrap().id - 1))
        .await
        .unwrap();
    assert_eq!(earlier.body["description"], "second");
    assert_eq!(print_ids(books).await, [ids[2].0, ids[0].0]);

    assert!(books.verify().await.unwrap().ok);
}

#[tokio::test]
async fn embedded_store() {
    let store = Store::open(temp_books("embedded")).await.unwrap();
    scenario(&store).await;
}

#[tokio::test]
async fn http_server_and_client() {
    let store = Store::open(temp_books("http")).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(counterfoil::server::serve_on(store, listener));
    let client = Client::new(format!("http://{addr}"));
    scenario(&client).await;
    let missing = client.entity(999_999, None).await.unwrap_err();
    assert_eq!(missing, Error::NotFound { id: 999_999 });
}

#[tokio::test]
async fn valuation_intervals_and_statements() {
    let store = Store::open(temp_books("reports")).await.unwrap();
    for (day, rate) in [("2025-01-01", "INR 80"), ("2025-02-01", "INR 90")] {
        let price = Price {
            date: date(day),
            commodity: "USD".into(),
            price: rate.parse().unwrap(),
        };
        create(&store, Kind::Price, &price).await;
    }
    for (day, description, postings) in [
        (
            "2025-01-03",
            "salary",
            vec![("Assets:Bank", Some("USD 100")), ("Income:Salary", None)],
        ),
        (
            "2025-01-20",
            "rent",
            vec![("Expenses:Rent", Some("USD 40")), ("Assets:Bank", None)],
        ),
        (
            "2025-02-03",
            "salary",
            vec![("Assets:Bank", Some("USD 100")), ("Income:Salary", None)],
        ),
    ] {
        create(
            &store,
            Kind::Transaction,
            &transaction(day, description, &postings),
        )
        .await;
    }

    let monthly = store
        .report(
            Report::Balance,
            &Query {
                account: vec!["^assets".into()],
                interval: Some(Interval::Monthly),
                value: Some("INR".into()),
                historical: true,
                ..Query::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        monthly["periods"],
        json!([{"begin": "2025-01-01", "end": "2025-02-01"}, {"begin": "2025-02-01", "end": "2025-03-01"}])
    );
    // 60 USD at 80 at January's end; 160 USD at 90 at February's end.
    assert_eq!(
        monthly["rows"][0]["amounts"],
        json!([[{"quantity": "4800", "commodity": "INR"}], [{"quantity": "14400", "commodity": "INR"}]])
    );

    let statement = store
        .report(
            Report::IncomeStatement,
            &Query {
                period: Some("2025-01".into()),
                ..Query::default()
            },
        )
        .await
        .unwrap();
    let names = statement["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["revenues", "expenses"]);
    assert_eq!(
        statement["net"],
        json!([[{"quantity": "-60", "commodity": "USD"}]])
    );
}

#[tokio::test]
async fn log_is_append_only_rebuildable_and_tamper_evident() {
    let path = temp_books("integrity");
    let store = Store::open(&path).await.unwrap();
    for n in 1..=3 {
        let t = transaction(
            "2025-03-01",
            &format!("t{n}"),
            &[("Expenses:Misc", Some("EUR 5")), ("Assets:Cash", None)],
        );
        create(&store, Kind::Transaction, &t).await;
    }
    let before = store
        .report(Report::Print, &Query::default())
        .await
        .unwrap();
    assert_eq!(store.rebuild().await.unwrap(), 3);
    assert_eq!(
        store
            .report(Report::Print, &Query::default())
            .await
            .unwrap(),
        before
    );

    let raw = sqlx::SqlitePool::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    for sql in [
        "UPDATE versions SET body = NULL",
        "DELETE FROM versions",
        "UPDATE commits SET note = 'edited'",
        "DELETE FROM commits",
    ] {
        let error = sqlx::query(sql).execute(&raw).await.unwrap_err();
        assert!(error.to_string().contains("append-only"), "{sql}: {error}");
    }

    // Someone who drops the guard and edits history is caught by verify.
    sqlx::query("DROP TRIGGER commits_no_update")
        .execute(&raw)
        .await
        .unwrap();
    sqlx::query("UPDATE commits SET writer = 'mallory' WHERE id = 2")
        .execute(&raw)
        .await
        .unwrap();
    let verify = store.verify().await.unwrap();
    assert!(!verify.ok);
    assert_eq!(verify.first_bad_commit, Some(2));
}

#[test]
fn cli_writes_and_reads_json() {
    let books = temp_books("cli");
    let run = |args: &[&str]| -> Value {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_counterfoil"))
            .arg("--books")
            .arg(&books)
            .args(["--writer", "cli-user"])
            .args(args)
            .output()
            .unwrap();
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let added = run(&[
        "add",
        "transaction",
        "--data",
        r#"{"date":"2025-04-03","description":"Lunch","postings":[{"account":"Expenses:Food","amount":"INR 500"},{"account":"Assets:Cash"}]}"#,
    ]);
    assert_eq!(added["commit"]["writer"], "cli-user");
    let balance = run(&["bal", "food"]);
    assert_eq!(balance["rows"][0]["amounts"][0][0]["quantity"], "500");
    let error = run(&["delete", "--id", "1", "--expect", "99"]);
    assert_eq!(error["error"]["code"], "conflict");
    assert_eq!(run(&["status"])["transactions"], 1);
}

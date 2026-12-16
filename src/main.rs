use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand};
use counterfoil::{
    Books, Change, Client, CommitId, CommitRequest, EntityId, Error, Interval, Kind, Query, Report,
    Result, Store,
};
use serde_json::{Value, json};

/// Immutable double-entry books on SQLite. Every command prints JSON.
#[derive(Parser)]
#[command(name = "counterfoil", version)]
struct Cli {
    /// SQLite file holding the books.
    #[arg(
        long,
        global = true,
        env = "COUNTERFOIL_BOOKS",
        default_value = "counterfoil.sqlite"
    )]
    books: PathBuf,
    /// Use a counterfoil server (e.g. http://127.0.0.1:8080) instead of --books.
    #[arg(long, global = true, env = "COUNTERFOIL_REMOTE")]
    remote: Option<String>,
    /// Recorded as the writer of commits made by this command.
    #[arg(long, global = true, env = "COUNTERFOIL_WRITER")]
    writer: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Head commit and record counts.
    Status,
    /// Apply a full commit request (JSON) with any number of changes.
    Commit {
        #[arg(long)]
        data: String,
    },
    /// Create an account, commodity, price or transaction from JSON.
    Add {
        #[arg(value_parser = parse_kind)]
        kind: Kind,
        #[arg(long)]
        data: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Replace a record with a new version (send back posting ids to keep
    /// their history).
    Update {
        #[arg(long)]
        id: EntityId,
        /// The version you last read; the update fails if it changed since.
        #[arg(long)]
        expect: CommitId,
        #[arg(long)]
        data: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Delete a record (its history is kept).
    Delete {
        #[arg(long)]
        id: EntityId,
        #[arg(long)]
        expect: CommitId,
        #[arg(long)]
        note: Option<String>,
    },
    /// Move a transaction directly after or before another on the same date.
    Move {
        #[arg(long)]
        id: EntityId,
        #[arg(long)]
        expect: CommitId,
        #[arg(long, conflicts_with = "before", required_unless_present = "before")]
        after: Option<EntityId>,
        #[arg(long)]
        before: Option<EntityId>,
        #[arg(long)]
        note: Option<String>,
    },
    /// A record now, or as of a commit.
    Show {
        #[arg(long)]
        id: EntityId,
        #[arg(long)]
        at: Option<CommitId>,
    },
    /// Who changed what on a record; --field narrows it to one field.
    History {
        #[arg(long)]
        id: EntityId,
        #[arg(long)]
        field: Option<String>,
    },
    /// Account names, declared and used.
    Accounts(ReportArgs),
    /// Commodity symbols, declared and used.
    Commodities(ReportArgs),
    /// Market prices.
    Prices(ReportArgs),
    /// Transactions in order.
    Print(ReportArgs),
    /// Postings with a running total.
    #[command(alias = "reg")]
    Register(ReportArgs),
    /// Account balances.
    #[command(alias = "bal")]
    Balance(ReportArgs),
    /// Assets, liabilities and equity.
    #[command(name = "balancesheet", alias = "bs")]
    BalanceSheet(ReportArgs),
    /// Revenues and expenses.
    #[command(name = "incomestatement", alias = "is")]
    IncomeStatement(ReportArgs),
    /// Recompute the commit hash chain.
    Verify,
    /// Rebuild every derived table from the stored versions (local only).
    Rebuild,
    /// Serve these books over HTTP (local only).
    Serve {
        #[arg(long, default_value = "127.0.0.1:8080")]
        addr: SocketAddr,
    },
}

#[derive(Args)]
struct ReportArgs {
    /// Account name regexes (case-insensitive).
    accounts: Vec<String>,
    /// Exclude accounts matching this regex.
    #[arg(long = "not")]
    not_account: Vec<String>,
    /// NAME or NAME=VALUE.
    #[arg(long)]
    tag: Vec<String>,
    #[arg(short, long)]
    begin: Option<NaiveDate>,
    /// Exclusive end date.
    #[arg(short, long)]
    end: Option<NaiveDate>,
    /// 2025, 2025Q2, 2025-03 or 2025-03-04.
    #[arg(short, long)]
    period: Option<String>,
    #[arg(long)]
    depth: Option<usize>,
    #[arg(short = 'D', long, group = "interval")]
    daily: bool,
    #[arg(short = 'W', long, group = "interval")]
    weekly: bool,
    #[arg(short = 'M', long, group = "interval")]
    monthly: bool,
    #[arg(short = 'Q', long, group = "interval")]
    quarterly: bool,
    #[arg(short = 'Y', long, group = "interval")]
    yearly: bool,
    /// Convert to this commodity at period end.
    #[arg(short = 'X', long)]
    value: Option<String>,
    /// Report at cost.
    #[arg(short = 'B', long)]
    cost: bool,
    /// Include balances from before --begin.
    #[arg(short = 'H', long)]
    historical: bool,
    /// Valuation date for open-ended reports (default: today).
    #[arg(long)]
    today: Option<NaiveDate>,
    #[arg(long)]
    limit: Option<i64>,
    #[arg(long)]
    offset: Option<i64>,
}

impl ReportArgs {
    fn query(&self) -> Query {
        let interval = [
            (self.daily, Interval::Daily),
            (self.weekly, Interval::Weekly),
            (self.monthly, Interval::Monthly),
            (self.quarterly, Interval::Quarterly),
            (self.yearly, Interval::Yearly),
        ]
        .into_iter()
        .find_map(|(set, interval)| set.then_some(interval));
        Query {
            account: self.accounts.clone(),
            not_account: self.not_account.clone(),
            tag: self.tag.clone(),
            begin: self.begin,
            end: self.end,
            period: self.period.clone(),
            depth: self.depth,
            interval,
            value: self.value.clone(),
            cost: self.cost,
            historical: self.historical,
            today: self.today,
            limit: self.limit,
            offset: self.offset,
        }
    }
}

fn parse_kind(raw: &str) -> std::result::Result<Kind, String> {
    raw.parse().map_err(|error: Error| error.to_string())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.remote.clone() {
        Some(url) => {
            if matches!(cli.command, Command::Rebuild | Command::Serve { .. }) {
                Err(Error::invalid(
                    "rebuild and serve need a local --books file",
                ))
            } else {
                run(&Client::new(url), &cli).await
            }
        }
        None => match Store::open(&cli.books).await {
            Ok(store) => run_local(store, &cli).await,
            Err(error) => Err(error),
        },
    };
    match result {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("{}", json!({"error": error}));
            ExitCode::FAILURE
        }
    }
}

async fn run_local(store: Store, cli: &Cli) -> Result<Value> {
    match &cli.command {
        Command::Rebuild => Ok(json!({"rebuilt_versions": store.rebuild().await?})),
        Command::Serve { addr } => {
            eprintln!(
                "counterfoil serving {} on http://{addr}",
                cli.books.display()
            );
            counterfoil::server::serve(store, *addr).await?;
            Ok(Value::Null)
        }
        _ => run(&store, cli).await,
    }
}

async fn run(books: &impl Books, cli: &Cli) -> Result<Value> {
    let commit = |changes: Vec<Change>, note: &Option<String>| {
        let mut request = CommitRequest::new(changes);
        request.writer = cli.writer.clone();
        request.note = note.clone();
        request
    };
    match &cli.command {
        Command::Status => to_json(&books.status().await?),
        Command::Commit { data } => {
            let mut request: CommitRequest = parse_json(data)?;
            if request.writer.is_none() {
                request.writer = cli.writer.clone();
            }
            to_json(&books.commit(request).await?)
        }
        Command::Add { kind, data, note } => {
            let change = Change::create(*kind, &parse_json::<Value>(data)?)?;
            to_json(&books.commit(commit(vec![change], note)).await?)
        }
        Command::Update {
            id,
            expect,
            data,
            note,
        } => {
            let kind = books.entity(*id, None).await?.kind;
            let change = Change::update(*id, *expect, kind, &parse_json::<Value>(data)?)?;
            to_json(&books.commit(commit(vec![change], note)).await?)
        }
        Command::Delete { id, expect, note } => to_json(
            &books
                .commit(commit(vec![Change::delete(*id, *expect)], note))
                .await?,
        ),
        Command::Move {
            id,
            expect,
            after,
            before,
            note,
        } => {
            let change = Change::Move {
                id: *id,
                expect_version: *expect,
                after: *after,
                before: *before,
            };
            to_json(&books.commit(commit(vec![change], note)).await?)
        }
        Command::Show { id, at } => to_json(&books.entity(*id, *at).await?),
        Command::History { id, field } => to_json(&books.history(*id, field.as_deref()).await?),
        Command::Accounts(args) => books.report(Report::Accounts, &args.query()).await,
        Command::Commodities(args) => books.report(Report::Commodities, &args.query()).await,
        Command::Prices(args) => books.report(Report::Prices, &args.query()).await,
        Command::Print(args) => books.report(Report::Print, &args.query()).await,
        Command::Register(args) => books.report(Report::Register, &args.query()).await,
        Command::Balance(args) => books.report(Report::Balance, &args.query()).await,
        Command::BalanceSheet(args) => books.report(Report::BalanceSheet, &args.query()).await,
        Command::IncomeStatement(args) => {
            books.report(Report::IncomeStatement, &args.query()).await
        }
        Command::Verify => to_json(&books.verify().await?),
        Command::Rebuild | Command::Serve { .. } => unreachable!("handled by run_local"),
    }
}

fn parse_json<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    serde_json::from_str(raw)
        .map_err(|error| Error::invalid(format!("invalid --data JSON: {error}")))
}

fn to_json(value: &impl serde::Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(Error::internal)
}

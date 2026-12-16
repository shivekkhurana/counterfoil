//! Reports over the current-state tables. Rows are filtered in SQL and
//! streamed, so memory stays bounded by the size of the result (accounts ×
//! periods), not by the number of postings. Sums use exact decimals.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use chrono::{Datelike, Days, Local, Months, NaiveDate};
use futures_util::TryStreamExt;
use regex::Regex;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, Sqlite};

use crate::error::{Error, Result};
use crate::model::{AccountType, Interval, Query, Report};
use crate::store::{Store, parse_date};

type Totals = BTreeMap<String, Decimal>;

pub async fn run(store: &Store, report: Report, query: &Query) -> Result<Value> {
    check_options(report, query)?;
    match report {
        Report::Accounts => accounts(store, query).await,
        Report::Commodities => commodities(store).await,
        Report::Prices => prices(store, query).await,
        Report::Print => print(store, query).await,
        Report::Register => register(store, query).await,
        Report::Balance | Report::BalanceSheet | Report::IncomeStatement => {
            balance(store, report, query).await
        }
    }
}

fn check_options(report: Report, query: &Query) -> Result<()> {
    const FILTERS: &[&str] = &["account", "not_account", "tag", "begin", "end", "period"];
    let allowed: Vec<&str> = match report {
        Report::Accounts => vec!["account", "not_account", "depth"],
        Report::Commodities => vec![],
        Report::Prices => vec!["begin", "end", "period"],
        Report::Print => [FILTERS, &["limit", "offset"]].concat(),
        Report::Register => [FILTERS, &["cost", "limit", "offset"]].concat(),
        Report::Balance | Report::BalanceSheet | Report::IncomeStatement => [
            FILTERS,
            &["depth", "interval", "value", "cost", "historical", "today"],
        ]
        .concat(),
    };
    let set = [
        ("account", !query.account.is_empty()),
        ("not_account", !query.not_account.is_empty()),
        ("tag", !query.tag.is_empty()),
        ("begin", query.begin.is_some()),
        ("end", query.end.is_some()),
        ("period", query.period.is_some()),
        ("depth", query.depth.is_some()),
        ("interval", query.interval.is_some()),
        ("value", query.value.is_some()),
        ("cost", query.cost),
        ("historical", query.historical),
        ("today", query.today.is_some()),
        ("limit", query.limit.is_some()),
        ("offset", query.offset.is_some()),
    ];
    for (option, is_set) in set {
        if is_set && !allowed.contains(&option) {
            return Err(Error::invalid(format!(
                "the {} report does not support {option}",
                report.as_str()
            )));
        }
    }
    if query.depth == Some(0) {
        return Err(Error::invalid("depth must be at least 1"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Filters
// ---------------------------------------------------------------------------

struct Filter {
    begin: Option<NaiveDate>,
    end: Option<NaiveDate>,
    include: Vec<String>,
    exclude: Vec<String>,
    tags: Vec<(String, Option<String>)>,
}

impl Filter {
    fn new(query: &Query) -> Result<Self> {
        let (begin, end) = date_range(query)?;
        let pattern = |raw: &String| {
            let pattern = format!("(?i){raw}");
            Regex::new(&pattern).map(|_| pattern).map_err(|error| {
                Error::invalid(format!("invalid account pattern {raw:?}: {error}"))
            })
        };
        Ok(Self {
            begin,
            end,
            include: query.account.iter().map(pattern).collect::<Result<_>>()?,
            exclude: query
                .not_account
                .iter()
                .map(pattern)
                .collect::<Result<_>>()?,
            tags: query
                .tag
                .iter()
                .map(|raw| match raw.split_once('=') {
                    Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
                    None => (raw.clone(), None),
                })
                .collect(),
        })
    }

    fn matches_account(&self, account: &str) -> bool {
        let matches = |pattern: &String| Regex::new(pattern).expect("checked").is_match(account);
        (self.include.is_empty() || self.include.iter().any(matches))
            && !self.exclude.iter().any(matches)
    }

    /// Conditions on `t.date`; `begin` is skipped for historical balances.
    fn push_dates(&self, sql: &mut QueryBuilder<Sqlite>, with_begin: bool) {
        if let Some(begin) = self.begin.filter(|_| with_begin) {
            sql.push(" AND t.date >= ").push_bind(begin.to_string());
        }
        if let Some(end) = self.end {
            sql.push(" AND t.date < ").push_bind(end.to_string());
        }
    }

    /// Conditions on posting `p` (account patterns and tags).
    fn push_postings(&self, sql: &mut QueryBuilder<Sqlite>) {
        if !self.include.is_empty() {
            sql.push(" AND (");
            for (index, pattern) in self.include.iter().enumerate() {
                if index > 0 {
                    sql.push(" OR ");
                }
                sql.push("p.account REGEXP ").push_bind(pattern.clone());
            }
            sql.push(")");
        }
        for pattern in &self.exclude {
            sql.push(" AND p.account NOT REGEXP ")
                .push_bind(pattern.clone());
        }
        for (name, value) in &self.tags {
            sql.push(
                " AND EXISTS (SELECT 1 FROM tags g WHERE g.transaction_id = p.transaction_id \
                 AND (g.posting_id IS NULL OR g.posting_id = p.id) AND g.name = ",
            )
            .push_bind(name.clone());
            if let Some(value) = value {
                sql.push(" AND g.value = ").push_bind(value.clone());
            }
            sql.push(")");
        }
    }

    fn has_posting_conditions(&self) -> bool {
        !self.include.is_empty() || !self.exclude.is_empty() || !self.tags.is_empty()
    }
}

fn date_range(query: &Query) -> Result<(Option<NaiveDate>, Option<NaiveDate>)> {
    let (mut begin, mut end) = (query.begin, query.end);
    if let Some(period) = &query.period {
        let (period_begin, period_end) = parse_period(period)?;
        begin = Some(begin.map_or(period_begin, |begin| begin.max(period_begin)));
        end = Some(end.map_or(period_end, |end| end.min(period_end)));
    }
    Ok((begin, end))
}

/// `2025`, `2025Q2`, `2025-03` or `2025-03-04` as a half-open date range.
pub fn parse_period(raw: &str) -> Result<(NaiveDate, NaiveDate)> {
    let invalid = || Error::invalid(format!("invalid period {raw:?}"));
    let ymd = |y: i32, m: u32, d: u32| NaiveDate::from_ymd_opt(y, m, d).ok_or_else(invalid);
    let year = |text: &str| -> Result<i32> {
        if text.len() == 4 {
            text.parse().map_err(|_| invalid())
        } else {
            Err(invalid())
        }
    };
    let (begin, months) = if let Some((y, q)) = raw.split_once(['Q', 'q']) {
        let quarter: u32 = q.parse().map_err(|_| invalid())?;
        if !(1..=4).contains(&quarter) {
            return Err(invalid());
        }
        (ymd(year(y)?, quarter * 3 - 2, 1)?, 3)
    } else {
        match raw.split('-').collect::<Vec<_>>().as_slice() {
            [y] => (ymd(year(y)?, 1, 1)?, 12),
            [y, m] => (ymd(year(y)?, m.parse().map_err(|_| invalid())?, 1)?, 1),
            [_, _, _] => {
                let day: NaiveDate = raw.parse().map_err(|_| invalid())?;
                return Ok((day, day + Days::new(1)));
            }
            _ => return Err(invalid()),
        }
    };
    Ok((begin, begin + Months::new(months)))
}

// ---------------------------------------------------------------------------
// Account types
// ---------------------------------------------------------------------------

struct AccountTypes {
    declared: HashMap<String, AccountType>,
    cache: HashMap<String, Option<AccountType>>,
}

impl AccountTypes {
    async fn load(store: &Store) -> Result<Self> {
        let rows = sqlx::query("SELECT name, type FROM accounts WHERE type IS NOT NULL")
            .fetch_all(store.pool())
            .await?;
        let declared = rows
            .into_iter()
            .map(|row| {
                Ok((
                    row.try_get::<String, _>("name")?,
                    row.try_get::<String, _>("type")?.parse()?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            declared,
            cache: HashMap::new(),
        })
    }

    /// The type declared on the account or its nearest ancestor, otherwise
    /// guessed from the top-level name the way hledger does.
    fn resolve(&mut self, account: &str) -> Option<AccountType> {
        if let Some(found) = self.cache.get(account) {
            return *found;
        }
        let mut name = account;
        let found = loop {
            if let Some(found) = self.declared.get(name) {
                break Some(*found);
            }
            match name.rsplit_once(':') {
                Some((parent, _)) => name = parent,
                None => break guess_type(name),
            }
        };
        self.cache.insert(account.to_owned(), found);
        found
    }
}

fn guess_type(top: &str) -> Option<AccountType> {
    let top = top.to_lowercase();
    if top.starts_with("asset") {
        Some(AccountType::Asset)
    } else if top.starts_with("liabilit") || top.starts_with("debt") {
        Some(AccountType::Liability)
    } else if top.starts_with("equity") {
        Some(AccountType::Equity)
    } else if top.starts_with("income") || top.starts_with("revenue") {
        Some(AccountType::Revenue)
    } else if top.starts_with("expense") {
        Some(AccountType::Expense)
    } else {
        None
    }
}

/// The section of a balance sheet or income statement an account belongs to.
fn section(report: Report, account_type: Option<AccountType>) -> Option<&'static str> {
    match (report, account_type) {
        (Report::Balance, _) => Some("all"),
        (Report::BalanceSheet, Some(AccountType::Asset | AccountType::Cash)) => Some("assets"),
        (Report::BalanceSheet, Some(AccountType::Liability)) => Some("liabilities"),
        (Report::BalanceSheet, Some(AccountType::Equity)) => Some("equity"),
        (Report::IncomeStatement, Some(AccountType::Revenue)) => Some("revenues"),
        (Report::IncomeStatement, Some(AccountType::Expense)) => Some("expenses"),
        _ => None,
    }
}

fn section_order(report: Report) -> &'static [&'static str] {
    match report {
        Report::BalanceSheet => &["assets", "liabilities", "equity"],
        Report::IncomeStatement => &["revenues", "expenses"],
        _ => &["all"],
    }
}

// ---------------------------------------------------------------------------
// Prices and valuation
// ---------------------------------------------------------------------------

struct PriceBook {
    /// (date, commodity, quantity, quote commodity), sorted by date.
    prices: Vec<(NaiveDate, String, Decimal, String)>,
}

impl PriceBook {
    async fn load(store: &Store) -> Result<Self> {
        let rows = sqlx::query(
            "SELECT date, commodity, quantity, quote_commodity FROM prices ORDER BY date, id",
        )
        .fetch_all(store.pool())
        .await?;
        let prices = rows
            .into_iter()
            .map(|row| {
                Ok((
                    parse_date(&row.try_get::<String, _>("date")?)?,
                    row.try_get("commodity")?,
                    decimal(&row.try_get::<String, _>("quantity")?)?,
                    row.try_get("quote_commodity")?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(Self { prices })
    }

    /// Latest rate on or before `date` along each edge, both directions.
    fn rates_at(&self, date: NaiveDate) -> HashMap<String, Vec<(String, Decimal)>> {
        let mut direct = BTreeMap::<(String, String), Decimal>::new();
        for (price_date, from, quantity, to) in &self.prices {
            if *price_date > date {
                break;
            }
            direct.insert((from.clone(), to.clone()), *quantity);
        }
        let mut graph = HashMap::<String, Vec<(String, Decimal)>>::new();
        for ((from, to), rate) in &direct {
            graph
                .entry(from.clone())
                .or_default()
                .push((to.clone(), *rate));
            if !direct.contains_key(&(to.clone(), from.clone())) && !rate.is_zero() {
                graph
                    .entry(to.clone())
                    .or_default()
                    .push((from.clone(), Decimal::ONE / rate));
            }
        }
        graph
    }
}

/// Convert to `target` through the shortest chain of rates; commodities with
/// no path to `target` are kept as they are.
fn convert(
    totals: &Totals,
    target: &str,
    graph: &HashMap<String, Vec<(String, Decimal)>>,
) -> Totals {
    let mut out = Totals::new();
    for (commodity, quantity) in totals {
        match rate(graph, commodity, target) {
            Some(rate) => *out.entry(target.to_owned()).or_default() += quantity * rate,
            None => *out.entry(commodity.clone()).or_default() += quantity,
        }
    }
    out
}

fn rate(graph: &HashMap<String, Vec<(String, Decimal)>>, from: &str, to: &str) -> Option<Decimal> {
    if from == to {
        return Some(Decimal::ONE);
    }
    let mut queue = VecDeque::from([(from.to_owned(), Decimal::ONE)]);
    let mut seen = BTreeSet::from([from.to_owned()]);
    while let Some((commodity, so_far)) = queue.pop_front() {
        for (next, edge) in graph.get(&commodity).into_iter().flatten() {
            if !seen.insert(next.clone()) {
                continue;
            }
            let combined = so_far.checked_mul(*edge)?;
            if next == to {
                return Some(combined);
            }
            queue.push_back((next.clone(), combined));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Balance, balance sheet, income statement
// ---------------------------------------------------------------------------

async fn balance(store: &Store, report: Report, query: &Query) -> Result<Value> {
    let filter = Filter::new(query)?;
    let mut types = AccountTypes::load(store).await?;
    let mut sql = QueryBuilder::<Sqlite>::new(
        "SELECT t.date, p.account, p.quantity, p.commodity, p.cost_quantity, p.cost_commodity \
         FROM postings p JOIN transactions t ON t.id = p.transaction_id WHERE 1 = 1",
    );
    filter.push_dates(&mut sql, !query.historical);
    filter.push_postings(&mut sql);

    let mut opening = BTreeMap::<String, Totals>::new();
    let mut cells = BTreeMap::<(NaiveDate, String), Totals>::new();
    let mut accounts = BTreeMap::<String, &'static str>::new();
    let mut seen_periods = BTreeSet::new();
    let single = NaiveDate::MIN;
    {
        let mut rows = sql.build().fetch(store.pool());
        while let Some(row) = rows.try_next().await? {
            let account: String = row.try_get("account")?;
            let Some(section) = section(report, types.resolve(&account)) else {
                continue;
            };
            let date = parse_date(&row.try_get::<String, _>("date")?)?;
            let (quantity, commodity) = posting_amount(&row, query.cost)?;
            let bucket = if filter.begin.is_some_and(|begin| date < begin) {
                None
            } else {
                let start = query
                    .interval
                    .map_or(single, |interval| period_start(date, interval));
                seen_periods.insert(start);
                Some(start)
            };
            for name in ancestors(&account, query.depth) {
                accounts.entry(name.clone()).or_insert(section);
                let totals = match bucket {
                    None => opening.entry(name).or_default(),
                    Some(start) => cells.entry((start, name)).or_default(),
                };
                *totals.entry(commodity.clone()).or_default() += quantity;
            }
        }
    }

    // Report periods: one, or every interval between the first and last.
    let periods: Vec<(Option<NaiveDate>, Option<NaiveDate>)> = match query.interval {
        None => vec![(filter.begin, filter.end)],
        Some(interval) => {
            let first = filter
                .begin
                .map(|begin| period_start(begin, interval))
                .or_else(|| seen_periods.first().copied());
            let last = filter
                .end
                .and_then(|end| end.pred_opt())
                .map(|end| period_start(end, interval))
                .or_else(|| seen_periods.last().copied());
            let mut periods = Vec::new();
            if let (Some(mut start), Some(last)) = (first, last) {
                while start <= last {
                    let next = next_period(start, interval);
                    periods.push((Some(start), Some(next)));
                    start = next;
                }
            }
            periods
        }
    };

    let today = query.today.unwrap_or_else(|| Local::now().date_naive());
    let price_book = match &query.value {
        Some(_) => Some(PriceBook::load(store).await?),
        None => None,
    };
    let graphs = periods
        .iter()
        .map(|(_, end)| {
            let date = end.and_then(|end| end.pred_opt()).unwrap_or(today);
            price_book.as_ref().map(|book| book.rates_at(date))
        })
        .collect::<Vec<_>>();

    // Per account and period, the (optionally cumulative, valued) totals.
    let mut rows = Vec::new();
    let mut section_totals = BTreeMap::<&str, Vec<Totals>>::new();
    for (account, section) in &accounts {
        let mut running = if query.historical {
            opening.get(account).cloned().unwrap_or_default()
        } else {
            Totals::new()
        };
        let mut amounts = Vec::new();
        for (index, (start, _)) in periods.iter().enumerate() {
            let start = match query.interval {
                Some(_) => start.expect("interval periods have a start"),
                None => single,
            };
            let key = (start, account.clone());
            let mut totals = if query.historical {
                add(&mut running, cells.get(&key));
                running.clone()
            } else {
                let mut totals = Totals::new();
                add(&mut totals, cells.get(&key));
                totals
            };
            if let (Some(target), Some(graph)) = (&query.value, &graphs[index]) {
                totals = convert(&totals, target, graph);
            }
            amounts.push(totals);
        }
        let parent_in_section = account
            .rsplit_once(':')
            .is_some_and(|(parent, _)| accounts.get(parent) == Some(section));
        if !parent_in_section {
            let sums = section_totals
                .entry(section)
                .or_insert_with(|| vec![Totals::new(); periods.len()]);
            for (sum, totals) in sums.iter_mut().zip(&amounts) {
                add(sum, Some(totals));
            }
        }
        rows.push((account.clone(), *section, amounts));
    }

    let periods_json = periods
        .iter()
        .map(|(begin, end)| json!({"begin": begin, "end": end}))
        .collect::<Vec<_>>();
    let row_json = |account: &str, amounts: &[Totals], types: &mut AccountTypes| {
        json!({
            "account": account,
            "depth": account.split(':').count(),
            "type": types.resolve(account).map(|t| t.as_str()),
            "amounts": amounts.iter().map(amounts_json).collect::<Vec<_>>(),
        })
    };
    let empty = vec![Totals::new(); periods.len()];
    if report == Report::Balance {
        let total = section_totals.get("all").unwrap_or(&empty);
        return Ok(json!({
            "report": "balance",
            "periods": periods_json,
            "rows": rows
                .iter()
                .map(|(account, _, amounts)| row_json(account, amounts, &mut types))
                .collect::<Vec<_>>(),
            "total": total.iter().map(amounts_json).collect::<Vec<_>>(),
        }));
    }
    let mut net = vec![Totals::new(); periods.len()];
    let mut sections = Vec::new();
    for name in section_order(report) {
        let total = section_totals.get(name).unwrap_or(&empty);
        for (sum, totals) in net.iter_mut().zip(total) {
            add(sum, Some(totals));
        }
        sections.push(json!({
            "name": name,
            "rows": rows
                .iter()
                .filter(|(_, section, _)| section == name)
                .map(|(account, _, amounts)| row_json(account, amounts, &mut types))
                .collect::<Vec<_>>(),
            "total": total.iter().map(amounts_json).collect::<Vec<_>>(),
        }));
    }
    Ok(json!({
        "report": report.as_str(),
        "periods": periods_json,
        "sections": sections,
        "net": net.iter().map(amounts_json).collect::<Vec<_>>(),
    }))
}

fn period_start(date: NaiveDate, interval: Interval) -> NaiveDate {
    match interval {
        Interval::Daily => date,
        Interval::Weekly => date - Days::new(u64::from(date.weekday().num_days_from_monday())),
        Interval::Monthly => date.with_day(1).expect("day 1"),
        Interval::Quarterly => {
            NaiveDate::from_ymd_opt(date.year(), (date.month0() / 3) * 3 + 1, 1).expect("date")
        }
        Interval::Yearly => NaiveDate::from_ymd_opt(date.year(), 1, 1).expect("date"),
    }
}

fn next_period(start: NaiveDate, interval: Interval) -> NaiveDate {
    match interval {
        Interval::Daily => start + Days::new(1),
        Interval::Weekly => start + Days::new(7),
        Interval::Monthly => start + Months::new(1),
        Interval::Quarterly => start + Months::new(3),
        Interval::Yearly => start + Months::new(12),
    }
}

/// The account (truncated to `depth`) and all of its parents.
fn ancestors(account: &str, depth: Option<usize>) -> Vec<String> {
    let segments = account.split(':').collect::<Vec<_>>();
    let deepest = depth.map_or(segments.len(), |depth| depth.min(segments.len()));
    (1..=deepest).map(|n| segments[..n].join(":")).collect()
}

// ---------------------------------------------------------------------------
// Register and print
// ---------------------------------------------------------------------------

async fn register(store: &Store, query: &Query) -> Result<Value> {
    let filter = Filter::new(query)?;
    let mut sql = QueryBuilder::<Sqlite>::new(
        "SELECT t.id AS transaction_id, t.date, t.description, p.id AS posting_id, p.account, \
                p.quantity, p.commodity, p.cost_quantity, p.cost_commodity \
         FROM postings p JOIN transactions t ON t.id = p.transaction_id WHERE 1 = 1",
    );
    filter.push_dates(&mut sql, true);
    filter.push_postings(&mut sql);
    sql.push(" ORDER BY t.date, t.order_key, t.id, p.idx");

    let skip = usize::try_from(query.offset.unwrap_or(0))
        .map_err(|_| Error::invalid("offset must not be negative"))?;
    let take = match query.limit {
        Some(limit) => {
            usize::try_from(limit).map_err(|_| Error::invalid("limit must not be negative"))?
        }
        None => usize::MAX,
    };
    let mut running = Totals::new();
    let mut out = Vec::new();
    let mut index = 0;
    let mut rows = sql.build().fetch(store.pool());
    while let Some(row) = rows.try_next().await? {
        if out.len() == take {
            break;
        }
        let (quantity, commodity) = posting_amount(&row, query.cost)?;
        *running.entry(commodity.clone()).or_default() += quantity;
        index += 1;
        if index <= skip {
            continue;
        }
        out.push(json!({
            "date": row.try_get::<String, _>("date")?,
            "transaction": row.try_get::<i64, _>("transaction_id")?,
            "description": row.try_get::<String, _>("description")?,
            "posting": row.try_get::<i64, _>("posting_id")?,
            "account": row.try_get::<String, _>("account")?,
            "amount": {"quantity": quantity.to_string(), "commodity": commodity},
            "total": amounts_json(&running),
        }));
    }
    Ok(json!({"report": "register", "rows": out}))
}

async fn print(store: &Store, query: &Query) -> Result<Value> {
    let filter = Filter::new(query)?;
    let mut sql = QueryBuilder::<Sqlite>::new("SELECT t.id FROM transactions t WHERE 1 = 1");
    filter.push_dates(&mut sql, true);
    if filter.has_posting_conditions() {
        sql.push(" AND EXISTS (SELECT 1 FROM postings p WHERE p.transaction_id = t.id");
        filter.push_postings(&mut sql);
        sql.push(")");
    }
    sql.push(" ORDER BY t.date, t.order_key, t.id LIMIT ")
        .push_bind(query.limit.unwrap_or(-1))
        .push(" OFFSET ")
        .push_bind(query.offset.unwrap_or(0));
    let ids = sql
        .build()
        .fetch_all(store.pool())
        .await?
        .into_iter()
        .map(|row| row.try_get::<i64, _>("id"))
        .collect::<Result<Vec<_>, _>>()?;

    let mut transactions = Vec::with_capacity(ids.len());
    for id in ids {
        let view = store.entity(id, None).await?;
        let mut body = view.body;
        let inferred = sqlx::query(
            "SELECT idx, quantity, commodity FROM postings WHERE transaction_id = ?1 AND inferred = 1",
        )
        .bind(id)
        .fetch_all(store.pool())
        .await?;
        for row in inferred {
            let index = usize::try_from(row.try_get::<i64, _>("idx")?).map_err(Error::internal)?;
            if let Some(posting) = body["postings"].get_mut(index) {
                posting["amount"] = json!({
                    "quantity": row.try_get::<String, _>("quantity")?,
                    "commodity": row.try_get::<String, _>("commodity")?,
                });
                posting["inferred"] = Value::Bool(true);
            }
        }
        body["id"] = json!(id);
        body["version"] = json!(view.version);
        transactions.push(body);
    }
    Ok(json!({"report": "print", "transactions": transactions}))
}

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

async fn accounts(store: &Store, query: &Query) -> Result<Value> {
    let filter = Filter::new(query)?;
    let mut types = AccountTypes::load(store).await?;
    let mut declared = HashMap::<String, i64>::new();
    for row in sqlx::query("SELECT id, name FROM accounts")
        .fetch_all(store.pool())
        .await?
    {
        declared.insert(row.try_get("name")?, row.try_get("id")?);
    }
    let mut names = BTreeSet::new();
    let used = sqlx::query("SELECT DISTINCT account FROM postings")
        .fetch_all(store.pool())
        .await?;
    for name in declared
        .keys()
        .cloned()
        .chain(used.into_iter().map(|row| row.get::<String, _>("account")))
    {
        names.extend(ancestors(&name, query.depth));
    }
    let rows = names
        .into_iter()
        .filter(|name| filter.matches_account(name))
        .map(|name| {
            json!({
                "account": name,
                "type": types.resolve(&name).map(|t| t.as_str()),
                "id": declared.get(&name),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({"report": "accounts", "accounts": rows}))
}

async fn commodities(store: &Store) -> Result<Value> {
    let mut declared = HashMap::<String, i64>::new();
    for row in sqlx::query("SELECT id, symbol FROM commodities")
        .fetch_all(store.pool())
        .await?
    {
        declared.insert(row.try_get("symbol")?, row.try_get("id")?);
    }
    let used = sqlx::query(
        "SELECT commodity AS symbol FROM postings \
         UNION SELECT cost_commodity FROM postings WHERE cost_commodity IS NOT NULL \
         UNION SELECT commodity FROM prices UNION SELECT quote_commodity FROM prices",
    )
    .fetch_all(store.pool())
    .await?;
    let symbols = declared
        .keys()
        .cloned()
        .chain(used.into_iter().map(|row| row.get::<String, _>("symbol")))
        .collect::<BTreeSet<_>>();
    let rows = symbols
        .into_iter()
        .map(|symbol| json!({"commodity": symbol, "id": declared.get(&symbol)}))
        .collect::<Vec<_>>();
    Ok(json!({"report": "commodities", "commodities": rows}))
}

async fn prices(store: &Store, query: &Query) -> Result<Value> {
    let (begin, end) = date_range(query)?;
    let mut sql = QueryBuilder::<Sqlite>::new(
        "SELECT id, date, commodity, quantity, quote_commodity FROM prices WHERE 1 = 1",
    );
    if let Some(begin) = begin {
        sql.push(" AND date >= ").push_bind(begin.to_string());
    }
    if let Some(end) = end {
        sql.push(" AND date < ").push_bind(end.to_string());
    }
    sql.push(" ORDER BY date, id");
    let rows = sql
        .build()
        .fetch_all(store.pool())
        .await?
        .into_iter()
        .map(|row| {
            Ok(json!({
                "id": row.try_get::<i64, _>("id")?,
                "date": row.try_get::<String, _>("date")?,
                "commodity": row.try_get::<String, _>("commodity")?,
                "price": {
                    "quantity": row.try_get::<String, _>("quantity")?,
                    "commodity": row.try_get::<String, _>("quote_commodity")?,
                },
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"report": "prices", "prices": rows}))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn posting_amount(row: &sqlx::sqlite::SqliteRow, at_cost: bool) -> Result<(Decimal, String)> {
    if at_cost && let Some(quantity) = row.try_get::<Option<String>, _>("cost_quantity")? {
        return Ok((decimal(&quantity)?, row.try_get("cost_commodity")?));
    }
    Ok((
        decimal(&row.try_get::<String, _>("quantity")?)?,
        row.try_get("commodity")?,
    ))
}

fn decimal(raw: &str) -> Result<Decimal> {
    raw.parse()
        .map_err(|_| Error::internal(format!("invalid stored quantity {raw:?}")))
}

fn add(into: &mut Totals, from: Option<&Totals>) {
    for (commodity, quantity) in from.into_iter().flatten() {
        *into.entry(commodity.clone()).or_default() += quantity;
    }
}

fn amounts_json(totals: &Totals) -> Value {
    Value::Array(
        totals
            .iter()
            .filter(|(_, quantity)| !quantity.is_zero())
            .map(|(commodity, quantity)| {
                json!({"quantity": quantity.to_string(), "commodity": commodity})
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(raw: &str) -> NaiveDate {
        raw.parse().unwrap()
    }

    #[test]
    fn periods_parse_to_half_open_ranges() {
        assert_eq!(
            parse_period("2025").unwrap(),
            (d("2025-01-01"), d("2026-01-01"))
        );
        assert_eq!(
            parse_period("2025Q4").unwrap(),
            (d("2025-10-01"), d("2026-01-01"))
        );
        assert_eq!(
            parse_period("2025-02").unwrap(),
            (d("2025-02-01"), d("2025-03-01"))
        );
        assert_eq!(
            parse_period("2025-02-28").unwrap(),
            (d("2025-02-28"), d("2025-03-01"))
        );
        for bad in ["25", "2025Q5", "2025-13", "2025-02-30", "x"] {
            assert!(parse_period(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn intervals_align_to_calendar_boundaries() {
        assert_eq!(
            period_start(d("2025-05-15"), Interval::Weekly),
            d("2025-05-12")
        );
        assert_eq!(
            period_start(d("2025-05-15"), Interval::Quarterly),
            d("2025-04-01")
        );
        assert_eq!(
            next_period(d("2025-10-01"), Interval::Quarterly),
            d("2026-01-01")
        );
    }

    #[test]
    fn ancestors_respect_depth() {
        assert_eq!(ancestors("A:B:C", None), ["A", "A:B", "A:B:C"]);
        assert_eq!(ancestors("A:B:C", Some(2)), ["A", "A:B"]);
    }

    #[test]
    fn conversion_uses_direct_inverse_and_chained_rates() {
        let book = PriceBook {
            prices: vec![
                (
                    d("2025-01-01"),
                    "EUR".into(),
                    Decimal::new(11, 1),
                    "USD".into(),
                ),
                (
                    d("2025-01-01"),
                    "USD".into(),
                    Decimal::from(80),
                    "INR".into(),
                ),
                (
                    d("2025-06-01"),
                    "EUR".into(),
                    Decimal::new(12, 1),
                    "USD".into(),
                ),
            ],
        };
        let totals = Totals::from([
            ("EUR".into(), Decimal::from(10)),
            ("XAU".into(), Decimal::ONE),
        ]);
        let march = convert(&totals, "INR", &book.rates_at(d("2025-03-01")));
        assert_eq!(march["INR"], Decimal::from(880));
        assert_eq!(march["XAU"], Decimal::ONE);
        let july = convert(&totals, "USD", &book.rates_at(d("2025-07-01")));
        assert_eq!(july["USD"], Decimal::from(12));
        let back = convert(
            &Totals::from([("INR".into(), Decimal::from(160))]),
            "USD",
            &book.rates_at(d("2025-03-01")),
        );
        assert_eq!(back["USD"].round_dp(10), Decimal::from(2));
    }
}

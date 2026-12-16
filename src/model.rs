//! Records, write requests and read results shared by the store, the HTTP
//! server and the client SDK.

use std::str::FromStr;
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};

pub type EntityId = i64;
pub type CommitId = i64;
pub type PostingId = i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Account,
    Commodity,
    Price,
    Transaction,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Commodity => "commodity",
            Self::Price => "price",
            Self::Transaction => "transaction",
        }
    }
}

impl FromStr for Kind {
    type Err = Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw {
            "account" => Ok(Self::Account),
            "commodity" => Ok(Self::Commodity),
            "price" => Ok(Self::Price),
            "transaction" => Ok(Self::Transaction),
            _ => Err(Error::invalid(format!("unknown kind {raw:?}"))),
        }
    }
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountType {
    Asset,
    Liability,
    Equity,
    Revenue,
    Expense,
    Cash,
    Conversion,
}

impl AccountType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asset => "asset",
            Self::Liability => "liability",
            Self::Equity => "equity",
            Self::Revenue => "revenue",
            Self::Expense => "expense",
            Self::Cash => "cash",
            Self::Conversion => "conversion",
        }
    }
}

impl FromStr for AccountType {
    type Err = Error;

    fn from_str(raw: &str) -> Result<Self> {
        serde_json::from_value(Value::String(raw.to_owned()))
            .map_err(|_| Error::invalid(format!("unknown account type {raw:?}")))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub name: String,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub account_type: Option<AccountType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commodity {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// A market price: on `date`, one unit of `commodity` was worth `price`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub date: NaiveDate,
    pub commodity: String,
    pub price: Amount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pending,
    Cleared,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Cleared => "cleared",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tag {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transaction {
    pub date: NaiveDate,
    /// Fractional order key within `date`. Assigned by the server; change it
    /// with a `move` change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    pub postings: Vec<Posting>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Posting {
    /// Assigned by the server. Send it back unchanged when updating so the
    /// history of this posting is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<PostingId>,
    pub account: String,
    /// At most one posting per transaction may omit its amount; it is
    /// inferred so the transaction balances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<Amount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Cost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
}

impl Posting {
    pub fn new(account: impl Into<String>, amount: Option<Amount>) -> Self {
        Self {
            id: None,
            account: account.into(),
            amount,
            cost: None,
            status: None,
            comment: None,
            tags: Vec::new(),
        }
    }
}

/// The price paid for a posting's amount: per unit (`@`) or in total (`@@`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Cost {
    Unit(Amount),
    Total(Amount),
}

// ---------------------------------------------------------------------------
// Amounts
// ---------------------------------------------------------------------------

/// A quantity of one commodity. Serializes as
/// `{"quantity": "12.50", "commodity": "USD"}` and also accepts the text
/// forms `"USD 12.50"`, `"12.50 USD"`, `"$-3"` and `"-$3"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "AmountInput")]
pub struct Amount {
    pub quantity: Decimal,
    pub commodity: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AmountInput {
    Text(String),
    Object {
        quantity: Decimal,
        commodity: String,
    },
}

impl TryFrom<AmountInput> for Amount {
    type Error = Error;

    fn try_from(input: AmountInput) -> Result<Self> {
        match input {
            AmountInput::Text(text) => text.parse(),
            AmountInput::Object {
                quantity,
                commodity,
            } => Amount::new(quantity, commodity),
        }
    }
}

impl Amount {
    pub fn new(quantity: Decimal, commodity: impl Into<String>) -> Result<Self> {
        let commodity = commodity.into();
        validate_commodity(&commodity)?;
        Ok(Self {
            quantity,
            commodity,
        })
    }
}

impl FromStr for Amount {
    type Err = Error;

    fn from_str(raw: &str) -> Result<Self> {
        const NUMBER: &str = r"[-+]?(?:\d[\d,]*)?(?:\.\d+)?";
        const SYMBOL: &str = r"[^\d\s\-+.,@]+";
        static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(r"^(-?)\s*({SYMBOL})\s*({NUMBER})$")).expect("regex")
        });
        static SUFFIX: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&format!(r"^({NUMBER})\s*({SYMBOL})$")).expect("regex"));
        let (prefix, suffix) = (&*PREFIX, &*SUFFIX);
        let text = raw.trim();
        let invalid = || Error::invalid(format!("cannot parse amount {raw:?}"));
        let (sign, commodity, digits) = if let Some(captures) = prefix.captures(text) {
            (
                captures[1].to_owned(),
                captures[2].to_owned(),
                captures[3].to_owned(),
            )
        } else if let Some(captures) = suffix.captures(text) {
            (
                String::new(),
                captures[2].to_owned(),
                captures[1].to_owned(),
            )
        } else {
            return Err(invalid());
        };
        if !digits.chars().any(|c| c.is_ascii_digit()) {
            return Err(invalid());
        }
        let mut quantity = Decimal::from_str(&digits.replace(',', "")).map_err(|_| invalid())?;
        if sign == "-" {
            if quantity.is_sign_negative() {
                return Err(invalid());
            }
            quantity = -quantity;
        }
        Amount::new(quantity, commodity)
    }
}

pub fn validate_commodity(symbol: &str) -> Result<()> {
    let ok = !symbol.is_empty()
        && !symbol
            .chars()
            .any(|c| c.is_whitespace() || c.is_ascii_digit() || "-+.,@\"".contains(c));
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "invalid commodity symbol {symbol:?}"
        )))
    }
}

pub fn validate_account_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.trim() == name
        && name.split(':').all(|segment| !segment.trim().is_empty());
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(format!("invalid account name {name:?}")))
    }
}

// ---------------------------------------------------------------------------
// Writes
// ---------------------------------------------------------------------------

/// One change inside a commit. A commit applies all of its changes or none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum Change {
    /// Create a record (no `id`) or replace an existing one with a new
    /// version (`id` and `expect_version` required).
    Put {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<EntityId>,
        kind: Kind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_version: Option<CommitId>,
        body: Value,
    },
    Delete {
        id: EntityId,
        expect_version: CommitId,
    },
    /// Reorder a transaction within its date, directly after or before
    /// another transaction on the same date.
    Move {
        id: EntityId,
        expect_version: CommitId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<EntityId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<EntityId>,
    },
}

impl Change {
    pub fn create(kind: Kind, body: &impl Serialize) -> Result<Self> {
        Ok(Self::Put {
            id: None,
            kind,
            expect_version: None,
            body: to_body(body)?,
        })
    }

    pub fn update(
        id: EntityId,
        expect_version: CommitId,
        kind: Kind,
        body: &impl Serialize,
    ) -> Result<Self> {
        Ok(Self::Put {
            id: Some(id),
            kind,
            expect_version: Some(expect_version),
            body: to_body(body)?,
        })
    }

    pub fn delete(id: EntityId, expect_version: CommitId) -> Self {
        Self::Delete { id, expect_version }
    }

    pub fn move_after(id: EntityId, expect_version: CommitId, anchor: EntityId) -> Self {
        Self::Move {
            id,
            expect_version,
            after: Some(anchor),
            before: None,
        }
    }

    pub fn move_before(id: EntityId, expect_version: CommitId, anchor: EntityId) -> Self {
        Self::Move {
            id,
            expect_version,
            after: None,
            before: Some(anchor),
        }
    }
}

fn to_body(body: &impl Serialize) -> Result<Value> {
    serde_json::to_value(body).map_err(Error::internal)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Reject the commit if any other commit landed after this head hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_head: Option<String>,
    pub changes: Vec<Change>,
}

impl CommitRequest {
    pub fn new(changes: Vec<Change>) -> Self {
        Self {
            changes,
            ..Self::default()
        }
    }

    pub fn writer(mut self, writer: impl Into<String>) -> Self {
        self.writer = Some(writer.into());
        self
    }

    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitInfo {
    pub id: CommitId,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub committed_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityVersion {
    pub id: EntityId,
    pub kind: Kind,
    pub version: CommitId,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitResult {
    /// `None` when every change was a no-op, so nothing was written.
    pub commit: Option<CommitInfo>,
    pub entities: Vec<EntityVersion>,
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

/// Head commit and record counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub head: Option<CommitInfo>,
    pub commits: i64,
    pub accounts: i64,
    pub commodities: i64,
    pub prices: i64,
    pub transactions: i64,
    pub postings: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityView {
    pub id: EntityId,
    pub kind: Kind,
    pub version: CommitId,
    pub deleted: bool,
    /// The record as of `version`; `null` once deleted.
    pub body: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub commit: CommitId,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub committed_at: String,
    /// The field that changed, e.g. `name`, `postings[12].amount`,
    /// `tags[trip]`. Empty when the whole record was created or deleted.
    pub path: String,
    pub old: Option<Value>,
    pub new: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyResult {
    pub ok: bool,
    pub commits: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_bad_commit: Option<CommitId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Report {
    Accounts,
    Commodities,
    Prices,
    Print,
    Register,
    Balance,
    BalanceSheet,
    IncomeStatement,
}

impl Report {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accounts => "accounts",
            Self::Commodities => "commodities",
            Self::Prices => "prices",
            Self::Print => "print",
            Self::Register => "register",
            Self::Balance => "balance",
            Self::BalanceSheet => "balancesheet",
            Self::IncomeStatement => "incomestatement",
        }
    }
}

impl FromStr for Report {
    type Err = Error;

    fn from_str(raw: &str) -> Result<Self> {
        serde_json::from_value(Value::String(raw.to_owned()))
            .map_err(|_| Error::invalid(format!("unknown report {raw:?}")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interval {
    Daily,
    Weekly,
    Monthly,
    Quarterly,
    Yearly,
}

/// Options for every report. Each report rejects options it does not use.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    /// Account name regexes (case-insensitive); a posting matches any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account: Vec<String>,
    /// Account name regexes to exclude.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_account: Vec<String>,
    /// `NAME` or `NAME=VALUE`; all must match (posting tags inherit
    /// transaction tags).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tag: Vec<String>,
    /// Inclusive start date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub begin: Option<NaiveDate>,
    /// Exclusive end date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<NaiveDate>,
    /// `2025`, `2025Q2`, `2025-03` or `2025-03-04`; intersected with
    /// begin/end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<Interval>,
    /// Convert to this commodity at each period's end (hledger's `-X`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Report postings at their cost (hledger's `-B`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cost: bool,
    /// Include everything before `begin` in the balances (hledger's `-H`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub historical: bool,
    /// Valuation date for open-ended reports; defaults to today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amount(raw: &str) -> Amount {
        raw.parse().unwrap()
    }

    #[test]
    fn amounts_parse_prefix_suffix_signs_and_grouping() {
        assert_eq!(amount("USD 1,250.50").quantity, Decimal::new(125050, 2));
        assert_eq!(amount("1,250.50 USD").commodity, "USD");
        assert_eq!(amount("$-3").quantity, Decimal::from(-3));
        assert_eq!(amount("-$3").quantity, Decimal::from(-3));
        assert_eq!(amount("INR .5").quantity, Decimal::new(5, 1));
        for bad in ["", "12", "USD", "USD 1 2", "--$3", "-$-3", "1.2.3 USD"] {
            assert!(bad.parse::<Amount>().is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn amounts_accept_text_or_object_and_serialize_as_object() {
        let from_text: Amount = serde_json::from_str(r#""EUR 7""#).unwrap();
        let from_object: Amount =
            serde_json::from_str(r#"{"quantity":"7","commodity":"EUR"}"#).unwrap();
        assert_eq!(from_text, from_object);
        assert_eq!(
            serde_json::to_string(&from_text).unwrap(),
            r#"{"quantity":"7","commodity":"EUR"}"#
        );
    }

    #[test]
    fn account_names_need_non_empty_segments() {
        assert!(validate_account_name("Assets:Bank:Checking").is_ok());
        for bad in ["", " Assets", "Assets:", "Assets::Bank"] {
            assert!(validate_account_name(bad).is_err());
        }
    }
}

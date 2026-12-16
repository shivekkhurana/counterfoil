//! Balancing a transaction: every commodity's postings must sum to zero,
//! counting postings with a cost in the cost's commodity. One posting may
//! omit its amount; it receives whatever balances the rest.

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::error::{Error, Result};
use crate::model::{Amount, Cost, Transaction};

/// A posting's amount after inference, plus its signed total cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub amount: Amount,
    pub inferred: bool,
    pub cost: Option<Amount>,
}

pub fn resolve(transaction: &Transaction) -> Result<Vec<Resolved>> {
    let mut residual = BTreeMap::<String, Decimal>::new();
    let mut precision = BTreeMap::<String, u32>::new();
    let mut resolved = Vec::with_capacity(transaction.postings.len());
    let mut missing = None;

    for (index, posting) in transaction.postings.iter().enumerate() {
        let Some(amount) = &posting.amount else {
            if posting.cost.is_some() {
                return Err(Error::invalid(format!(
                    "posting to {} has a cost but no amount",
                    posting.account
                )));
            }
            if missing.replace(index).is_some() {
                return Err(Error::invalid(
                    "only one posting per transaction may omit its amount",
                ));
            }
            resolved.push(None);
            continue;
        };
        note_precision(&mut precision, amount);
        let cost = match &posting.cost {
            None => None,
            Some(Cost::Unit(unit)) | Some(Cost::Total(unit))
                if unit.quantity.is_sign_negative() =>
            {
                return Err(Error::invalid("costs cannot be negative"));
            }
            Some(Cost::Unit(unit) | Cost::Total(unit)) if unit.commodity == amount.commodity => {
                return Err(Error::invalid(
                    "a cost must be in a different commodity from the amount",
                ));
            }
            Some(Cost::Unit(unit)) => {
                note_precision(&mut precision, unit);
                Some(Amount {
                    quantity: amount.quantity * unit.quantity,
                    commodity: unit.commodity.clone(),
                })
            }
            Some(Cost::Total(total)) => {
                note_precision(&mut precision, total);
                let quantity = if amount.quantity.is_sign_negative() {
                    -total.quantity
                } else {
                    total.quantity
                };
                Some(Amount {
                    quantity,
                    commodity: total.commodity.clone(),
                })
            }
        };
        let weight = cost.as_ref().unwrap_or(amount);
        *residual.entry(weight.commodity.clone()).or_default() += weight.quantity;
        resolved.push(Some(Resolved {
            amount: amount.clone(),
            inferred: false,
            cost,
        }));
    }

    let unbalanced = residual
        .into_iter()
        .filter(|(commodity, quantity)| !quantity.round_dp(precision[commodity]).is_zero())
        .collect::<Vec<_>>();

    if let Some(index) = missing {
        let [(commodity, quantity)] = unbalanced.as_slice() else {
            return Err(Error::invalid(if unbalanced.is_empty() {
                "cannot infer the missing amount: the other postings already balance"
            } else {
                "cannot infer the missing amount: the other postings leave more than one commodity"
            }));
        };
        resolved[index] = Some(Resolved {
            amount: Amount {
                quantity: (-quantity).round_dp(precision[commodity]),
                commodity: commodity.clone(),
            },
            inferred: true,
            cost: None,
        });
    } else if !unbalanced.is_empty() {
        return Err(Error::Unbalanced {
            residual: unbalanced
                .into_iter()
                .map(|(commodity, quantity)| Amount {
                    quantity,
                    commodity,
                })
                .collect(),
        });
    }

    Ok(resolved.into_iter().map(|r| r.expect("resolved")).collect())
}

fn note_precision(precision: &mut BTreeMap<String, u32>, amount: &Amount) {
    let scale = precision.entry(amount.commodity.clone()).or_default();
    *scale = (*scale).max(amount.quantity.scale());
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;
    use crate::model::Posting;

    fn transaction(postings: Vec<Posting>) -> Transaction {
        Transaction {
            date: NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
            order: None,
            status: None,
            code: None,
            description: String::new(),
            comment: None,
            tags: Vec::new(),
            postings,
        }
    }

    fn posting(account: &str, amount: Option<&str>) -> Posting {
        Posting::new(account, amount.map(|raw| raw.parse().unwrap()))
    }

    #[test]
    fn infers_the_single_missing_amount() {
        let resolved = resolve(&transaction(vec![
            posting("Expenses:Food", Some("INR 500.50")),
            posting("Assets:Cash", None),
        ]))
        .unwrap();
        assert!(resolved[1].inferred);
        assert_eq!(resolved[1].amount, "INR -500.50".parse().unwrap());
    }

    #[test]
    fn rejects_unbalanced_and_ambiguous_transactions() {
        let error = resolve(&transaction(vec![
            posting("Expenses:Food", Some("INR 500")),
            posting("Assets:Cash", Some("INR -400")),
        ]))
        .unwrap_err();
        assert_eq!(
            error,
            Error::Unbalanced {
                residual: vec!["INR 100".parse().unwrap()]
            }
        );
        assert!(
            resolve(&transaction(vec![
                posting("A", Some("INR 1")),
                posting("B", Some("USD 1")),
                posting("C", None),
            ]))
            .is_err()
        );
        assert!(resolve(&transaction(vec![posting("A", None), posting("B", None)])).is_err());
    }

    #[test]
    fn costs_balance_in_the_cost_commodity() {
        let mut unit = posting("Assets:Brokerage", Some("AAPL 10"));
        unit.cost = Some(Cost::Unit("USD 150.25".parse().unwrap()));
        let resolved = resolve(&transaction(vec![unit, posting("Assets:Cash", None)])).unwrap();
        assert_eq!(resolved[0].cost, Some("USD 1502.50".parse().unwrap()));
        assert_eq!(resolved[1].amount, "USD -1502.50".parse().unwrap());

        let mut total = posting("Assets:Cash:EUR", Some("EUR -100"));
        total.cost = Some(Cost::Total("USD 108".parse().unwrap()));
        let resolved = resolve(&transaction(vec![
            total,
            posting("Assets:Cash:USD", Some("USD 108")),
        ]))
        .unwrap();
        assert_eq!(resolved[0].cost, Some("USD -108".parse().unwrap()));
    }
}

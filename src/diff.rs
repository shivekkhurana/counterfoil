//! Field-level history: flatten two versions of a record into paths and
//! compare them. One commit that changes three fields yields three changes.

use std::collections::BTreeMap;

use serde_json::Value;

/// One changed field. `None` means the field was absent on that side.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldChange {
    pub path: String,
    pub old: Option<Value>,
    pub new: Option<Value>,
}

/// Compare two versions. A created or deleted record is a single change with
/// an empty path instead of one change per field.
pub fn diff(old: Option<&Value>, new: Option<&Value>) -> Vec<FieldChange> {
    match (old, new) {
        (None, None) => Vec::new(),
        (None, Some(_)) | (Some(_), None) => vec![FieldChange {
            path: String::new(),
            old: old.cloned(),
            new: new.cloned(),
        }],
        (Some(old), Some(new)) => {
            let old = flatten(old);
            let new = flatten(new);
            let mut paths = old.keys().chain(new.keys()).collect::<Vec<_>>();
            paths.sort();
            paths.dedup();
            paths
                .into_iter()
                .filter(|path| old.get(*path) != new.get(*path))
                .map(|path| FieldChange {
                    path: path.clone(),
                    old: old.get(path).cloned(),
                    new: new.get(path).cloned(),
                })
                .collect()
        }
    }
}

/// Flatten a record into `path -> value`. Lists of postings are keyed by
/// posting id (`postings[12].amount`) and lists of tags by name
/// (`tags[trip]`), each with a `.order` entry listing the keys in order, so
/// edits, additions, removals and reorders are all visible separately.
pub fn flatten(value: &Value) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    walk(String::new(), value, &mut out);
    out
}

fn walk(path: String, value: &Value, out: &mut BTreeMap<String, Value>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                walk(join(&path, key), child, out);
            }
        }
        Value::Array(items) if !items.is_empty() && items.iter().all(is_keyed_by_id) => {
            let mut order = Vec::new();
            for item in items {
                let key = item["id"].to_string();
                order.push(item["id"].clone());
                let item_path = format!("{path}[{key}]");
                for (field, child) in item.as_object().expect("object") {
                    if field != "id" {
                        walk(join(&item_path, field), child, out);
                    }
                }
            }
            out.insert(format!("{path}.order"), Value::Array(order));
        }
        Value::Array(items) if !items.is_empty() && items.iter().all(is_tag) => {
            let mut order = Vec::new();
            for item in items {
                let name = item["name"].as_str().expect("tag name");
                order.push(Value::String(name.to_owned()));
                let tag_value = item.get("value").cloned().unwrap_or(Value::Null);
                out.insert(format!("{path}[{name}]"), tag_value);
            }
            out.insert(format!("{path}.order"), Value::Array(order));
        }
        _ => {
            out.insert(path, value.clone());
        }
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn is_keyed_by_id(value: &Value) -> bool {
    value.get("id").is_some_and(Value::is_i64)
}

fn is_tag(value: &Value) -> bool {
    value.as_object().is_some_and(|map| {
        map.get("name").is_some_and(Value::is_string)
            && map.keys().all(|key| key == "name" || key == "value")
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn paths(changes: &[FieldChange]) -> Vec<&str> {
        changes.iter().map(|change| change.path.as_str()).collect()
    }

    #[test]
    fn one_commit_can_change_several_fields() {
        let old = json!({"date": "2025-04-03", "description": "Lunch", "postings": [
            {"id": 7, "account": "Expenses:Food", "amount": {"quantity": "25", "commodity": "USD"}},
            {"id": 8, "account": "Assets:Cash"}
        ]});
        let new = json!({"date": "2025-04-04", "description": "Lunch", "postings": [
            {"id": 7, "account": "Expenses:Food", "amount": {"quantity": "27", "commodity": "USD"}},
            {"id": 8, "account": "Assets:Cash"}
        ]});
        let changes = diff(Some(&old), Some(&new));
        assert_eq!(paths(&changes), ["date", "postings[7].amount.quantity"]);
        assert_eq!(changes[1].old, Some(json!("25")));
        assert_eq!(changes[1].new, Some(json!("27")));
    }

    #[test]
    fn reorders_additions_and_removals_are_separate_changes() {
        let old = json!({"postings": [{"id": 1, "account": "A"}, {"id": 2, "account": "B"}],
                         "tags": [{"name": "trip"}, {"name": "client", "value": "acme"}]});
        let new = json!({"postings": [{"id": 2, "account": "B"}, {"id": 3, "account": "C"}],
                         "tags": [{"name": "client", "value": "globex"}]});
        let changes = diff(Some(&old), Some(&new));
        assert_eq!(
            paths(&changes),
            [
                "postings.order",
                "postings[1].account",
                "postings[3].account",
                "tags.order",
                "tags[client]",
                "tags[trip]",
            ]
        );
        assert_eq!(changes[5].new, None);
    }

    #[test]
    fn creation_and_deletion_are_single_changes() {
        let body = json!({"name": "Assets:Cash"});
        assert_eq!(paths(&diff(None, Some(&body))), [""]);
        assert_eq!(paths(&diff(Some(&body), None)), [""]);
        assert!(diff(Some(&body), Some(&body)).is_empty());
    }
}

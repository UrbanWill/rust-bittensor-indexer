//! Rows of one route on both sides, compared field by field as raw JSON.

use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

/// How one side answered a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// Rows of the route's shape.
    Rows,
    /// An HTTP status other than 200.
    Http(u16),
    /// A transport error, or a body that is not the route's shape.
    Failed(String),
}

/// One difference between our answer and the squid's.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Diff {
    /// The squid has the row and we do not.
    Missing {
        /// The route.
        route: &'static str,
        /// The row's key, as `netuid=5`.
        key: String,
    },
    /// We have the row and the squid does not.
    Extra {
        /// The route.
        route: &'static str,
        /// The row's key, as `netuid=5`.
        key: String,
    },
    /// Both sides have the row, and one field differs.
    Field {
        /// The route.
        route: &'static str,
        /// The row's key, as `netuid=5`.
        key: String,
        /// The field.
        field: &'static str,
        /// Our value, null when the field is absent.
        ours: Value,
        /// The squid's value, null when the field is absent.
        theirs: Value,
    },
    /// A side did not answer the request with rows. `key` names the request, empty for a route
    /// with one request.
    Status {
        /// The route.
        route: &'static str,
        /// The request.
        key: String,
        /// How we answered.
        ours: Reply,
        /// How the squid answered.
        theirs: Reply,
    },
    /// No block of our last 100 holds the pools the squid answered.
    Unaligned {
        /// The route.
        route: &'static str,
    },
    /// Our `/validators`, which ranks the hotkeys the requests are sampled from, gave no rows.
    NoSample {
        /// The route.
        route: &'static str,
        /// How our `/validators` answered.
        ours: Reply,
    },
    /// Both sides have the row at different positions among the rows both sides have.
    Order {
        /// The route.
        route: &'static str,
        /// The row's key, as `netuid=5`.
        key: String,
        /// Our position, from 1.
        ours: usize,
        /// The squid's position, from 1.
        theirs: usize,
    },
}

impl fmt::Display for Diff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Diff::Missing { key, .. } => write!(f, "{key}: missing, the squid has the row"),
            Diff::Extra { key, .. } => write!(f, "{key}: extra, the squid lacks the row"),
            Diff::Field {
                key,
                field,
                ours,
                theirs,
                ..
            } => write!(f, "{key} {field}: ours {ours}, theirs {theirs}"),
            Diff::Status {
                key, ours, theirs, ..
            } => {
                let request = if key.is_empty() { "request" } else { key };
                write!(f, "{request}: ours {ours}, theirs {theirs}")
            }
            Diff::Unaligned { .. } => {
                write!(f, "no block of our last 100 holds the squid's pools")
            }
            Diff::NoSample { ours, .. } => {
                write!(f, "no hotkeys to sample, our /validators: {ours}")
            }
            Diff::Order {
                key, ours, theirs, ..
            } => write!(f, "{key} order: ours at {ours}, theirs at {theirs}"),
        }
    }
}

impl fmt::Display for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reply::Rows => write!(f, "rows"),
            Reply::Http(status) => write!(f, "HTTP {status}"),
            Reply::Failed(why) => write!(f, "failed ({why})"),
        }
    }
}

/// Compares `ours` with `theirs`, rows matched by the `key` fields. Only the fields in `keep` are
/// compared, and those in `apy` through `apy_matches` when both are numbers. The differences come
/// in the squid's row order, then our extra rows in our order.
pub fn compare_rows(
    route: &'static str,
    ours: &[Value],
    theirs: &[Value],
    key: &[&str],
    keep: &[&'static str],
    apy: &[&str],
) -> Vec<Diff> {
    let our_keys: Vec<String> = ours.iter().map(|row| row_key(row, key)).collect();
    let mut first_of: HashMap<&str, &Value> = HashMap::new();
    for (k, row) in our_keys.iter().zip(ours) {
        first_of.entry(k).or_insert(row);
    }

    let mut diffs = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for row in theirs {
        let k = row_key(row, key);
        let ours = first_of.get(k.as_str());
        if !seen.insert(k.clone()) {
            diffs.push(Diff::Missing { route, key: k });
            continue;
        }
        let Some(ours) = ours else {
            diffs.push(Diff::Missing { route, key: k });
            continue;
        };
        for &field in keep {
            let a = ours.get(field).unwrap_or(&Value::Null);
            let b = row.get(field).unwrap_or(&Value::Null);
            let same = match (a.as_f64(), b.as_f64()) {
                (Some(x), Some(y)) if apy.contains(&field) => apy_matches(x, y),
                _ => a == b,
            };
            if !same {
                diffs.push(Diff::Field {
                    route,
                    key: k.clone(),
                    field,
                    ours: a.clone(),
                    theirs: b.clone(),
                });
            }
        }
    }

    let mut counted: HashSet<&str> = HashSet::new();
    for k in &our_keys {
        if !counted.insert(k) || !seen.contains(k) {
            diffs.push(Diff::Extra {
                route,
                key: k.clone(),
            });
        }
    }

    diffs
}

/// The rows both sides hold whose positions differ, and of those the keys that only traded places
/// with a row of equal `sort` value.
///
/// Positions count only the rows both sides hold, so that one missing row does not move every
/// row after it. Where our row at a position is not the squid's, our row is out of order. It is
/// tied when, on both sides, its `sort` value equals that of the row the squid has there. A
/// repeated key counts at its first row, as in `compare_rows`.
pub fn compare_order(
    route: &'static str,
    ours: &[Value],
    theirs: &[Value],
    key: &[&str],
    sort: &str,
) -> (Vec<Diff>, BTreeSet<String>) {
    let ours = first_rows(ours, key);
    let theirs = first_rows(theirs, key);
    let our_rows: HashMap<&str, &Value> = ours.iter().map(|(k, row)| (k.as_str(), *row)).collect();
    let their_rows: HashMap<&str, &Value> =
        theirs.iter().map(|(k, row)| (k.as_str(), *row)).collect();
    let shared = |rows: &[(String, &Value)], other: &HashMap<&str, &Value>| -> Vec<String> {
        rows.iter()
            .map(|(k, _)| k)
            .filter(|k| other.contains_key(k.as_str()))
            .cloned()
            .collect()
    };
    let our_order = shared(&ours, &their_rows);
    let their_order = shared(&theirs, &our_rows);
    let their_position: HashMap<&str, usize> = their_order
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect();
    let sort_of = |rows: &HashMap<&str, &Value>, k: &str| {
        rows.get(k)
            .and_then(|row| row.get(sort))
            .unwrap_or(&Value::Null)
            .clone()
    };

    let mut diffs = Vec::new();
    let mut tied = BTreeSet::new();
    for (i, (k, at_theirs)) in our_order.iter().zip(&their_order).enumerate() {
        if k == at_theirs {
            continue;
        }
        let theirs = their_position.get(k.as_str()).copied().unwrap_or(i);
        diffs.push(Diff::Order {
            route,
            key: k.clone(),
            ours: i + 1,
            theirs: theirs + 1,
        });
        if sort_of(&our_rows, k) == sort_of(&our_rows, at_theirs)
            && sort_of(&their_rows, k) == sort_of(&their_rows, at_theirs)
        {
            tied.insert(k.clone());
        }
    }

    (diffs, tied)
}

/// Each key's first row, in the order of `rows`.
fn first_rows<'a>(rows: &'a [Value], key: &[&str]) -> Vec<(String, &'a Value)> {
    let mut seen = HashSet::new();
    rows.iter()
        .map(|row| (row_key(row, key), row))
        .filter(|(k, _)| seen.insert(k.clone()))
        .collect()
}

/// Whether our APY `ours` matches the squid's `theirs`: `|a - b| <= 1e-4 × (1 + |b|)`. Never
/// for NaN.
pub fn apy_matches(ours: f64, theirs: f64) -> bool {
    (ours - theirs).abs() <= 1e-4 * (1.0 + theirs.abs())
}

/// `netuid=5`, or `netuid=5 hotkey=5F...` for several fields. A string shows without quotes, and
/// an absent field as `null`.
pub fn row_key(row: &Value, key: &[&str]) -> String {
    key.iter()
        .map(|&field| match row.get(field) {
            Some(Value::String(s)) => format!("{field}={s}"),
            Some(value) => format!("{field}={value}"),
            None => format!("{field}=null"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ROUTE: &str = "test";

    fn compare(ours: Value, theirs: Value, keep: &[&'static str], apy: &[&str]) -> Vec<Diff> {
        let (Value::Array(ours), Value::Array(theirs)) = (ours, theirs) else {
            panic!("arrays only");
        };
        compare_rows(ROUTE, &ours, &theirs, &["netuid"], keep, apy)
    }

    fn field(key: &str, field: &'static str, ours: Value, theirs: Value) -> Diff {
        Diff::Field {
            route: ROUTE,
            key: key.to_owned(),
            field,
            ours,
            theirs,
        }
    }

    #[test]
    fn compare_rows_float_zero_equals_integer_zero() {
        let ours = json!([{ "netuid": 1, "apy": 0.0 }]);
        let theirs = json!([{ "netuid": 1, "apy": 0 }]);

        assert_eq!(compare(ours, theirs, &["apy"], &["apy"]), []);
    }

    #[test]
    fn compare_rows_float_zero_differs_from_integer_zero_outside_apy() {
        let ours = json!([{ "netuid": 1, "stake": 0.0 }]);
        let theirs = json!([{ "netuid": 1, "stake": 0 }]);

        assert_eq!(
            compare(ours, theirs, &["stake"], &[]),
            [field("netuid=1", "stake", json!(0.0), json!(0))]
        );
    }

    #[test]
    fn compare_rows_number_against_string_is_a_difference() {
        let ours = json!([{ "netuid": 1, "total_tao": "7", "apy": "0.5" }]);
        let theirs = json!([{ "netuid": 1, "total_tao": 7, "apy": 0.5 }]);

        assert_eq!(
            compare(ours, theirs, &["total_tao", "apy"], &["apy"]),
            [
                field("netuid=1", "total_tao", json!("7"), json!(7)),
                field("netuid=1", "apy", json!("0.5"), json!(0.5)),
            ]
        );
    }

    #[test]
    fn compare_rows_null_against_number_is_a_difference() {
        let ours = json!([{ "netuid": 1, "apy": null }, { "netuid": 2 }]);
        let theirs = json!([{ "netuid": 1, "apy": 0 }, { "netuid": 2, "apy": 3 }]);

        assert_eq!(
            compare(ours, theirs, &["apy"], &["apy"]),
            [
                field("netuid=1", "apy", Value::Null, json!(0)),
                field("netuid=2", "apy", Value::Null, json!(3)),
            ]
        );
    }

    #[test]
    fn compare_rows_reports_missing_then_extra_rows_in_order() {
        let ours = json!([{ "netuid": 9 }, { "netuid": 1 }, { "netuid": 8 }]);
        let theirs = json!([{ "netuid": 3 }, { "netuid": 1 }, { "netuid": 2 }]);

        assert_eq!(
            compare(ours, theirs, &["netuid"], &[]),
            [
                Diff::Missing {
                    route: ROUTE,
                    key: "netuid=3".to_owned()
                },
                Diff::Missing {
                    route: ROUTE,
                    key: "netuid=2".to_owned()
                },
                Diff::Extra {
                    route: ROUTE,
                    key: "netuid=9".to_owned()
                },
                Diff::Extra {
                    route: ROUTE,
                    key: "netuid=8".to_owned()
                },
            ]
        );
    }

    #[test]
    fn compare_rows_ignores_a_field_outside_keep() {
        let ours = json!([{ "netuid": 1, "price": "2", "basket": [1] }]);
        let theirs = json!([{ "netuid": 1, "price": "2", "updatedAtBlock": 5 }]);

        assert_eq!(compare(ours, theirs, &["price"], &[]), []);
    }

    #[test]
    fn compare_rows_apy_inside_and_just_outside_the_tolerance() {
        let ours = json!([{ "netuid": 1, "apy": 2.000_29 }, { "netuid": 2, "apy": 2.000_31 }]);
        let theirs = json!([{ "netuid": 1, "apy": 2 }, { "netuid": 2, "apy": 2 }]);

        assert_eq!(
            compare(ours, theirs, &["apy"], &["apy"]),
            [field("netuid=2", "apy", json!(2.000_31), json!(2))]
        );
    }

    #[test]
    fn compare_rows_reports_a_repeated_key_on_either_side() {
        let ours = json!([{ "netuid": 1, "price": "1" }, { "netuid": 1, "price": "9" }]);
        let theirs = json!([
            { "netuid": 1, "price": "1" },
            { "netuid": 1, "price": "1" },
        ]);

        assert_eq!(
            compare(ours, theirs, &["price"], &[]),
            [
                Diff::Missing {
                    route: ROUTE,
                    key: "netuid=1".to_owned()
                },
                Diff::Extra {
                    route: ROUTE,
                    key: "netuid=1".to_owned()
                },
            ]
        );
    }

    #[test]
    fn compare_rows_renders_a_key_of_several_fields() {
        let ours = json!([{ "netuid": 1, "hotkey": "5F" }]);
        let Value::Array(ours) = ours else {
            panic!("an array");
        };

        assert_eq!(
            compare_rows(ROUTE, &ours, &[], &["netuid", "hotkey"], &[], &[]),
            [Diff::Extra {
                route: ROUTE,
                key: "netuid=1 hotkey=5F".to_owned()
            }]
        );
    }

    fn order(ours: Value, theirs: Value) -> (Vec<Diff>, BTreeSet<String>) {
        let (Value::Array(ours), Value::Array(theirs)) = (ours, theirs) else {
            panic!("arrays only");
        };
        compare_order(ROUTE, &ours, &theirs, &["hotkey"], "stake")
    }

    fn moved(key: &str, ours: usize, theirs: usize) -> Diff {
        Diff::Order {
            route: ROUTE,
            key: key.to_owned(),
            ours,
            theirs,
        }
    }

    #[test]
    fn compare_order_finds_nothing_in_the_same_order() {
        let rows = json!([{ "hotkey": "a", "stake": "9" }, { "hotkey": "b", "stake": "9" }]);

        assert_eq!(order(rows.clone(), rows), (vec![], BTreeSet::new()));
    }

    #[test]
    fn compare_order_swap_inside_a_tie_is_tied() {
        let ours = json!([
            { "hotkey": "a", "stake": "9" },
            { "hotkey": "b", "stake": "5" },
            { "hotkey": "c", "stake": "5" },
        ]);
        let theirs = json!([
            { "hotkey": "a", "stake": "9" },
            { "hotkey": "c", "stake": "5" },
            { "hotkey": "b", "stake": "5" },
        ]);

        assert_eq!(
            order(ours, theirs),
            (
                vec![moved("hotkey=b", 2, 3), moved("hotkey=c", 3, 2)],
                BTreeSet::from(["hotkey=b".to_owned(), "hotkey=c".to_owned()]),
            )
        );
    }

    #[test]
    fn compare_order_swap_of_different_values_is_not_tied() {
        let ours = json!([{ "hotkey": "a", "stake": "9" }, { "hotkey": "b", "stake": "5" }]);
        let theirs = json!([{ "hotkey": "b", "stake": "5" }, { "hotkey": "a", "stake": "9" }]);

        assert_eq!(
            order(ours, theirs),
            (
                vec![moved("hotkey=a", 1, 2), moved("hotkey=b", 2, 1)],
                BTreeSet::new(),
            )
        );
    }

    #[test]
    fn compare_order_tie_on_one_side_only_is_not_tied() {
        let ours = json!([{ "hotkey": "a", "stake": "5" }, { "hotkey": "b", "stake": "5" }]);
        let theirs = json!([{ "hotkey": "b", "stake": "6" }, { "hotkey": "a", "stake": "5" }]);

        assert_eq!(
            order(ours, theirs),
            (
                vec![moved("hotkey=a", 1, 2), moved("hotkey=b", 2, 1)],
                BTreeSet::new(),
            )
        );
    }

    #[test]
    fn compare_order_a_row_on_one_side_moves_no_other_row() {
        let ours = json!([
            { "hotkey": "a", "stake": "9" },
            { "hotkey": "x", "stake": "8" },
            { "hotkey": "b", "stake": "7" },
            { "hotkey": "c", "stake": "6" },
        ]);
        let theirs = json!([
            { "hotkey": "y", "stake": "10" },
            { "hotkey": "a", "stake": "9" },
            { "hotkey": "b", "stake": "7" },
            { "hotkey": "c", "stake": "6" },
        ]);

        assert_eq!(order(ours, theirs), (vec![], BTreeSet::new()));
    }

    #[test]
    fn compare_rows_apy_tolerance_rejects_nan() {
        assert!(apy_matches(1.0, 1.0));
        assert!(!apy_matches(f64::NAN, 1.0));
        assert!(!apy_matches(1.0, f64::NAN));
    }
}

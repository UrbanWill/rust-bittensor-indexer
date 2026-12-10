//! The differences we expect from the squid on purpose, reported apart from the others.

use super::compare::Diff;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fmt;

/// A difference the decisions record as deliberate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Deviation {
    /// The row's position or `rank` differs only within a run of equal sort values, which we break
    /// by key and the squid leaves arbitrary (D28).
    TieOrder {
        /// The route.
        route: &'static str,
        /// The row's key, as `hotkey=5F...`.
        key: String,
    },
}

impl fmt::Display for Deviation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Deviation::TieOrder { key, .. } => {
                write!(f, "{key}: order within a tie, documented (D28)")
            }
        }
    }
}

/// What the deviation checks need to know beyond the differences.
#[derive(Debug, Default)]
pub struct DeviationContext {
    /// The `(route, key)` of each row that only traded places with rows of equal sort value.
    pub tied: BTreeSet<(&'static str, String)>,
}

/// Splits `diffs` into the differences and the documented deviations. A position or `rank` that
/// differs for a tied row is a `TieOrder`, one per row. Every other difference stays one.
pub fn split_deviations(diffs: Vec<Diff>, ctx: &DeviationContext) -> (Vec<Diff>, Vec<Deviation>) {
    let mut kept = Vec::new();
    let mut deviations = Vec::new();
    for diff in diffs {
        let tie = match &diff {
            Diff::Order { route, key, .. }
            | Diff::Field {
                route,
                key,
                field: "rank",
                ..
            } if ctx.tied.contains(&(*route, key.clone())) => Deviation::TieOrder {
                route,
                key: key.clone(),
            },
            _ => {
                kept.push(diff);
                continue;
            }
        };
        if !deviations.contains(&tie) {
            deviations.push(tie);
        }
    }

    (kept, deviations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat_diff::compare::Reply;
    use serde_json::json;

    const ROUTE: &str = "validators";

    fn tied(keys: &[&str]) -> DeviationContext {
        DeviationContext {
            tied: keys.iter().map(|k| (ROUTE, (*k).to_owned())).collect(),
        }
    }

    fn rank(key: &str, ours: u32, theirs: u32) -> Diff {
        Diff::Field {
            route: ROUTE,
            key: key.to_owned(),
            field: "rank",
            ours: json!(ours),
            theirs: json!(theirs),
        }
    }

    fn order(key: &str, ours: usize, theirs: usize) -> Diff {
        Diff::Order {
            route: ROUTE,
            key: key.to_owned(),
            ours,
            theirs,
        }
    }

    #[test]
    fn split_deviations_a_tied_order_and_rank_give_one_tie_order() {
        let diffs = vec![rank("hotkey=a", 2, 3), order("hotkey=a", 2, 3)];

        assert_eq!(
            split_deviations(diffs, &tied(&["hotkey=a"])),
            (
                vec![],
                vec![Deviation::TieOrder {
                    route: ROUTE,
                    key: "hotkey=a".to_owned()
                }]
            )
        );
    }

    #[test]
    fn split_deviations_keeps_an_untied_rank_and_order() {
        let diffs = vec![rank("hotkey=b", 2, 3), order("hotkey=b", 2, 3)];

        assert_eq!(
            split_deviations(diffs.clone(), &tied(&["hotkey=a"])),
            (diffs, vec![])
        );
    }

    #[test]
    fn split_deviations_passes_other_differences_through() {
        let diffs = vec![
            Diff::Field {
                route: ROUTE,
                key: "hotkey=a".to_owned(),
                field: "name",
                ours: json!("A"),
                theirs: json!("B"),
            },
            Diff::Missing {
                route: ROUTE,
                key: "hotkey=a".to_owned(),
            },
            Diff::Status {
                route: ROUTE,
                key: String::new(),
                ours: Reply::Http(503),
                theirs: Reply::Rows,
            },
            Diff::Order {
                route: "pools",
                key: "hotkey=a".to_owned(),
                ours: 1,
                theirs: 2,
            },
        ];

        assert_eq!(
            split_deviations(diffs.clone(), &tied(&["hotkey=a"])),
            (diffs, vec![])
        );
    }
}

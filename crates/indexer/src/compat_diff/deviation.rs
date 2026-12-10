//! The differences we expect from the squid on purpose, reported apart from the others.

use super::compare::{Diff, Reply};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::RangeInclusive;

/// The two APY fields of a stake row.
pub const APY_FIELDS: &[&str] = &["thirty_day_apy", "thirty_day_apy_gross"];

/// A row or a request of a route, as `(route, key)`.
pub type Key = (&'static str, String);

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
    /// The row's APY differs, and one of the epochs or basket snapshots it is computed from lies
    /// between the start of our 30-day window and the start of the squid's. Ours ends at the
    /// job's checkpoint and the squid's at its clock (D28).
    ApyWindowEdge {
        /// The route.
        route: &'static str,
        /// The row's key, as `netuid=5 hotkey=5F...`.
        key: String,
    },
    /// The squid answered the request with a 500, and our answer holds a row whose APY the
    /// squid's SQL fails on, where ours is null (D29).
    SquidApyError {
        /// The route.
        route: &'static str,
        /// The request, as `netuid=5`.
        key: String,
    },
}

impl fmt::Display for Deviation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Deviation::TieOrder { key, .. } => {
                write!(f, "{key}: order within a tie, documented (D28)")
            }
            Deviation::ApyWindowEdge { key, .. } => {
                write!(
                    f,
                    "{key}: APY at the edge of the 30-day window, documented (D28)"
                )
            }
            Deviation::SquidApyError { key, .. } => {
                write!(
                    f,
                    "{key}: squid HTTP 500 where its APY SQL fails, documented (D29)"
                )
            }
        }
    }
}

/// Where the 30-day window of one job's rows starts on each side, and the rows near there.
#[derive(Debug)]
pub struct WindowEdge {
    /// Where our window started while the routes were fetched: 30 days before the job's
    /// checkpoint, from the checkpoint read before the fetches to the one read after.
    pub ours: RangeInclusive<DateTime<Utc>>,
    /// Where the squid's started: 30 days before the clock, from before the fetches to after,
    /// and wider by what the squid's clock may differ from ours.
    pub squid: RangeInclusive<DateTime<Utc>>,
    /// The `ts` of the job's rows near both starts, by the stake row each is computed into.
    pub ts: BTreeMap<Key, Vec<DateTime<Utc>>>,
}

impl WindowEdge {
    /// The span from the earliest of the two starts to the latest, both inclusive. A row in it
    /// may be inside one side's window and outside the other's.
    pub fn hull(&self) -> RangeInclusive<DateTime<Utc>> {
        *self.ours.start().min(self.squid.start())..=*self.ours.end().max(self.squid.end())
    }

    fn holds(&self, row: &Key) -> bool {
        let hull = self.hull();

        self.ts
            .get(row)
            .is_some_and(|ts| ts.iter().any(|ts| hull.contains(ts)))
    }
}

/// What the deviation checks need to know beyond the differences.
#[derive(Debug, Default)]
pub struct DeviationContext {
    /// Each row that only traded places with rows of equal sort value.
    pub tied: BTreeSet<Key>,
    /// The window of the epochs, which the APY of a stake off the root subnet is computed from.
    /// `None` for a route without an APY, and when the `epochs` job has never run.
    pub epochs: Option<WindowEdge>,
    /// The window of the basket snapshots, which the APR of a stake on the root subnet is
    /// computed from. `None` as `epochs`, for the `baskets` job.
    pub baskets: Option<WindowEdge>,
    /// Each request that we answered with a row the squid's SQL fails on (D29).
    pub squid_sql_fails: BTreeSet<Key>,
}

/// Splits `diffs` into the differences and the documented deviations, one per row or request.
/// Every other difference stays one.
///
/// - A position or `rank` that differs for a tied row is a `TieOrder`.
/// - An APY field that differs on a row with a `ts` in the hull of its window's edge is an
///   `ApyWindowEdge`. An epoch counts against the `epochs` edge and a basket snapshot against
///   the `baskets` edge.
/// - A squid 500 on a request that we answered with a row its SQL fails on is a `SquidApyError`.
pub fn split_deviations(diffs: Vec<Diff>, ctx: &DeviationContext) -> (Vec<Diff>, Vec<Deviation>) {
    let mut kept = Vec::new();
    let mut deviations = Vec::new();
    for diff in diffs {
        match documented(&diff, ctx) {
            Some(deviation) if deviations.contains(&deviation) => {}
            Some(deviation) => deviations.push(deviation),
            None => kept.push(diff),
        }
    }

    (kept, deviations)
}

/// The deviation that `diff` is, if the decisions record it.
fn documented(diff: &Diff, ctx: &DeviationContext) -> Option<Deviation> {
    let on_edge = |row: &Key| {
        [&ctx.epochs, &ctx.baskets]
            .into_iter()
            .flatten()
            .any(|edge| edge.holds(row))
    };

    match diff {
        Diff::Order { route, key, .. }
        | Diff::Field {
            route,
            key,
            field: "rank",
            ..
        } if ctx.tied.contains(&(*route, key.clone())) => Some(Deviation::TieOrder {
            route,
            key: key.clone(),
        }),
        Diff::Field {
            route, key, field, ..
        } if APY_FIELDS.contains(field) && on_edge(&(*route, key.clone())) => {
            Some(Deviation::ApyWindowEdge {
                route,
                key: key.clone(),
            })
        }
        Diff::Status {
            route,
            key,
            ours: Reply::Rows,
            theirs: Reply::Http(500),
        } if ctx.squid_sql_fails.contains(&(*route, key.clone())) => {
            Some(Deviation::SquidApyError {
                route,
                key: key.clone(),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::{Value, json};

    const ROUTE: &str = "validators";

    fn tied(keys: &[&str]) -> DeviationContext {
        DeviationContext {
            tied: keys.iter().map(|k| (ROUTE, (*k).to_owned())).collect(),
            ..DeviationContext::default()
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

    const STAKES: &str = "subnet_validators";
    const ON_SUBNET: &str = "netuid=5 hotkey=5F";
    const ON_ROOT: &str = "netuid=0 hotkey=5F";

    /// A time of 13 October 2025.
    fn at(hms: (u32, u32, u32)) -> DateTime<Utc> {
        let (hour, min, sec) = hms;
        Utc.with_ymd_and_hms(2025, 10, 13, hour, min, sec).unwrap()
    }

    /// Both edges at a clock of 16:10:00 to 16:10:10, 30 days on. The squid's windows start
    /// there, a minute wider on each side. The `epochs` job lags the clock by ten minutes and
    /// moved one block, so our window of the epochs starts from 16:00:00 to 16:00:12. The
    /// `baskets` job lags by an hour, so our window of the snapshots starts at 15:10:00.
    ///
    /// `epochs` and `baskets` name the stake row of each epoch and each snapshot, and its `ts`.
    fn edges(
        epochs: &[(&str, DateTime<Utc>)],
        baskets: &[(&str, DateTime<Utc>)],
    ) -> DeviationContext {
        let squid = at((16, 9, 0))..=at((16, 11, 10));
        let ts = |rows: &[(&str, DateTime<Utc>)]| {
            let mut ts: BTreeMap<Key, Vec<DateTime<Utc>>> = BTreeMap::new();
            for (key, at) in rows {
                ts.entry((STAKES, (*key).to_owned())).or_default().push(*at);
            }
            ts
        };

        DeviationContext {
            epochs: Some(WindowEdge {
                ours: at((16, 0, 0))..=at((16, 0, 12)),
                squid: squid.clone(),
                ts: ts(epochs),
            }),
            baskets: Some(WindowEdge {
                ours: at((15, 10, 0))..=at((15, 10, 0)),
                squid,
                ts: ts(baskets),
            }),
            ..DeviationContext::default()
        }
    }

    fn apy(key: &str, field: &'static str, ours: Value, theirs: Value) -> Diff {
        Diff::Field {
            route: STAKES,
            key: key.to_owned(),
            field,
            ours,
            theirs,
        }
    }

    fn window_edge(key: &str) -> Deviation {
        Deviation::ApyWindowEdge {
            route: STAKES,
            key: key.to_owned(),
        }
    }

    #[test]
    fn split_deviations_an_apy_with_an_epoch_between_the_boundaries_is_a_window_edge() {
        let diffs = vec![
            apy(ON_SUBNET, "thirty_day_apy", json!(0.5), json!(0.4)),
            apy(ON_SUBNET, "thirty_day_apy_gross", Value::Null, json!(0.6)),
        ];

        for inside in [at((16, 0, 0)), at((16, 5, 0)), at((16, 11, 10))] {
            assert_eq!(
                split_deviations(diffs.clone(), &edges(&[(ON_SUBNET, inside)], &[])),
                (vec![], vec![window_edge(ON_SUBNET)]),
                "{inside}"
            );
        }
    }

    #[test]
    fn split_deviations_an_apy_with_an_epoch_one_second_outside_the_hull_stays_a_difference() {
        let diffs = vec![apy(ON_SUBNET, "thirty_day_apy", json!(0.5), json!(0.4))];

        for outside in [at((15, 59, 59)), at((16, 11, 11))] {
            assert_eq!(
                split_deviations(diffs.clone(), &edges(&[(ON_SUBNET, outside)], &[])),
                (diffs.clone(), vec![]),
                "{outside}"
            );
        }
    }

    #[test]
    fn split_deviations_an_epoch_of_another_row_makes_no_window_edge() {
        let diffs = vec![apy(ON_SUBNET, "thirty_day_apy", json!(0.5), json!(0.4))];
        let other_row = edges(&[("netuid=5 hotkey=5G", at((16, 5, 0)))], &[]);
        let other_route = DeviationContext {
            epochs: Some(WindowEdge {
                ours: at((16, 0, 0))..=at((16, 0, 12)),
                squid: at((16, 9, 0))..=at((16, 11, 10)),
                ts: BTreeMap::from([(
                    ("validator_subnets", ON_SUBNET.to_owned()),
                    vec![at((16, 5, 0))],
                )]),
            }),
            ..DeviationContext::default()
        };

        for ctx in [other_row, other_route, DeviationContext::default()] {
            assert_eq!(
                split_deviations(diffs.clone(), &ctx),
                (diffs.clone(), vec![])
            );
        }
    }

    #[test]
    fn split_deviations_a_root_row_uses_the_baskets_boundary_and_a_subnet_row_the_epochs() {
        let root = vec![apy(ON_ROOT, "thirty_day_apy", Value::Null, json!(0.1))];
        let subnet = vec![apy(ON_SUBNET, "thirty_day_apy", json!(0.5), json!(0.4))];
        // 15:30 is past the start of the `baskets` window and before that of the `epochs` one.
        let only_baskets = at((15, 30, 0));

        assert_eq!(
            split_deviations(root, &edges(&[], &[(ON_ROOT, only_baskets)])),
            (vec![], vec![window_edge(ON_ROOT)])
        );
        assert_eq!(
            split_deviations(subnet.clone(), &edges(&[(ON_SUBNET, only_baskets)], &[])),
            (subnet, vec![])
        );
    }

    #[test]
    fn split_deviations_a_stake_or_a_missing_row_at_the_edge_stays_a_difference() {
        let diffs = vec![
            apy(ON_SUBNET, "stake", json!("5"), json!("6")),
            Diff::Missing {
                route: STAKES,
                key: ON_SUBNET.to_owned(),
            },
            Diff::Extra {
                route: STAKES,
                key: ON_SUBNET.to_owned(),
            },
        ];

        assert_eq!(
            split_deviations(diffs.clone(), &edges(&[(ON_SUBNET, at((16, 5, 0)))], &[])),
            (diffs, vec![])
        );
    }

    fn status(key: &str, ours: Reply, theirs: Reply) -> Diff {
        Diff::Status {
            route: STAKES,
            key: key.to_owned(),
            ours,
            theirs,
        }
    }

    fn squid_sql_fails_on(key: &str) -> DeviationContext {
        DeviationContext {
            squid_sql_fails: BTreeSet::from([(STAKES, key.to_owned())]),
            ..DeviationContext::default()
        }
    }

    #[test]
    fn split_deviations_a_squid_500_on_a_request_its_sql_fails_on_is_a_squid_apy_error() {
        let diffs = vec![status("netuid=5", Reply::Rows, Reply::Http(500))];

        assert_eq!(
            split_deviations(diffs, &squid_sql_fails_on("netuid=5")),
            (
                vec![],
                vec![Deviation::SquidApyError {
                    route: STAKES,
                    key: "netuid=5".to_owned()
                }]
            )
        );
    }

    #[test]
    fn split_deviations_any_other_answer_of_a_side_stays_a_difference() {
        let diffs = vec![
            status("netuid=6", Reply::Rows, Reply::Http(500)),
            status("netuid=5", Reply::Rows, Reply::Http(404)),
            status(
                "netuid=5",
                Reply::Rows,
                Reply::Failed("timed out".to_owned()),
            ),
            status("netuid=5", Reply::Http(503), Reply::Http(500)),
            Diff::Status {
                route: "validator_subnets",
                key: "netuid=5".to_owned(),
                ours: Reply::Rows,
                theirs: Reply::Http(500),
            },
        ];

        assert_eq!(
            split_deviations(diffs.clone(), &squid_sql_fails_on("netuid=5")),
            (diffs, vec![])
        );
    }
}

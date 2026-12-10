//! The differences we expect from the squid on purpose, reported apart from the others.

use super::compare::{Diff, Reply};
use bt_domain::{Timestamp, window_start};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The two APY fields of a stake row.
pub const APY_FIELDS: &[&str] = &["thirty_day_apy", "thirty_day_apy_gross"];

/// A row or a request of a route, as `(route, key)`.
pub type Key = (&'static str, String);

const SQUID_CLOCK_SLACK: TimeDelta = TimeDelta::seconds(60);

/// The 20 blocks the snapshot window allows the squid to be behind, at 12 seconds each.
const SQUID_MAX_LAG: TimeDelta = TimeDelta::seconds(240);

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
    /// The row's APY differs, and one of the epochs or basket snapshots it is computed from is
    /// inside one side's 30-day window and outside the other's. Ours ends at the job's checkpoint
    /// and starts 30 days before it. The squid's starts 30 days before its clock and ends at the
    /// newest block it has committed (D28).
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
                    "{key}: APY at an edge of the 30-day window, documented (D28)"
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

/// The times after `after`, up to `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// The time the span starts after.
    pub after: DateTime<Utc>,
    /// The last time of the span.
    pub to: DateTime<Utc>,
}

impl Span {
    fn holds(&self, ts: DateTime<Utc>) -> bool {
        self.after < ts && ts <= self.to
    }
}

/// Where the two ends of one job's 30-day window were on either side while the routes were
/// fetched, and the job's rows near there. A row in `start` or in `end` may be inside one side's
/// window and outside the other's.
#[derive(Debug)]
pub struct WindowEdges {
    /// From the earliest start of a window to the latest. Both sides count the rows after their
    /// start, so a row at the earliest start is in no window.
    pub start: Span,
    /// From the earliest end of a window to the latest. Both sides count the rows up to their
    /// end, so a row at the earliest end is in every window.
    pub end: Span,
    /// The `ts` of the job's rows in `start` and in `end`, by the stake row each is computed
    /// into.
    pub ts: BTreeMap<Key, Vec<DateTime<Utc>>>,
}

impl WindowEdges {
    /// The edges of a job's window, with no rows. `checkpoint` is the `last_block_ts` of the
    /// job's checkpoint and `clock` is our clock, each read before the fetches and after them.
    ///
    /// Our window ends at the checkpoint. The squid's ends at the newest block it has committed,
    /// which is no more than `SQUID_MAX_LAG` behind our clock and no more than
    /// `SQUID_CLOCK_SLACK` past it. Ours starts 30 days before its end, and the squid's 30 days
    /// before its own clock, which is within `SQUID_CLOCK_SLACK` of ours.
    pub fn during(
        checkpoint: (DateTime<Utc>, DateTime<Utc>),
        clock: (DateTime<Utc>, DateTime<Utc>),
    ) -> WindowEdges {
        let start_of = |end: DateTime<Utc>| window_start(Timestamp(end)).0;
        let ours = (
            checkpoint.0.min(checkpoint.1),
            checkpoint.0.max(checkpoint.1),
        );

        WindowEdges {
            start: Span {
                after: start_of(ours.0).min(start_of(clock.0) - SQUID_CLOCK_SLACK),
                to: start_of(ours.1).max(start_of(clock.1) + SQUID_CLOCK_SLACK),
            },
            end: Span {
                after: ours.0.min(clock.0 - SQUID_MAX_LAG),
                to: ours.1.max(clock.1 + SQUID_CLOCK_SLACK),
            },
            ts: BTreeMap::new(),
        }
    }

    fn holds(&self, row: &Key) -> bool {
        self.ts.get(row).is_some_and(|ts| {
            ts.iter()
                .any(|ts| self.start.holds(*ts) || self.end.holds(*ts))
        })
    }
}

/// What the deviation checks need to know beyond the differences.
#[derive(Debug, Default)]
pub struct DeviationContext {
    /// Each row that only traded places with rows of equal sort value.
    pub tied: BTreeSet<Key>,
    /// The window of the epochs, which the APY of a stake off the root subnet is computed from.
    /// `None` when no APY differs, and when the `epochs` job has never run.
    pub epochs: Option<WindowEdges>,
    /// The window of the basket snapshots, which the APR of a stake on the root subnet is
    /// computed from. `None` as `epochs`, for the `baskets` job.
    pub baskets: Option<WindowEdges>,
    /// Each request that we answered with a row the squid's SQL fails on (D29).
    pub squid_sql_fails: BTreeSet<Key>,
}

/// Splits `diffs` into the differences and the documented deviations, one per row or request.
/// Every other difference stays one.
///
/// - A position or `rank` that differs for a tied row is a `TieOrder`.
/// - An APY field that differs on a row with a `ts` at the start or at the end of its window is
///   an `ApyWindowEdge`. An epoch counts against the `epochs` edges and a basket snapshot
///   against the `baskets` edges.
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

fn documented(diff: &Diff, ctx: &DeviationContext) -> Option<Deviation> {
    let on_edge = |row: &Key| {
        [&ctx.epochs, &ctx.baskets]
            .into_iter()
            .flatten()
            .any(|edges| edges.holds(row))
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

    /// A time of 13 September 2025, the day the windows start.
    fn start(hms: (u32, u32, u32)) -> DateTime<Utc> {
        let (hour, min, sec) = hms;
        Utc.with_ymd_and_hms(2025, 9, 13, hour, min, sec).unwrap()
    }

    /// A time of 13 October 2025, the day the windows end.
    fn end(hms: (u32, u32, u32)) -> DateTime<Utc> {
        start(hms) + TimeDelta::days(30)
    }

    /// The edges of both jobs for fetches from a clock of 16:10:00 to 16:10:10 on 13 October.
    /// The squid's windows start from 16:09:00 to 16:11:10 on 13 September and end from 16:06:00
    /// to 16:11:10 on 13 October.
    ///
    /// The `epochs` job moved one block, from 16:09:48 to 16:10:00. The `baskets` job stayed at
    /// its snapshot of 15:10:00.
    ///
    /// `epochs` and `baskets` name the stake row of each epoch and each snapshot, and its `ts`.
    fn edges(
        epochs: &[(&str, DateTime<Utc>)],
        baskets: &[(&str, DateTime<Utc>)],
    ) -> DeviationContext {
        let clock = (end((16, 10, 0)), end((16, 10, 10)));
        let during = |checkpoint, rows: &[(&str, DateTime<Utc>)]| {
            let mut edges = WindowEdges::during(checkpoint, clock);
            for (key, at) in rows {
                let row = (STAKES, (*key).to_owned());
                edges.ts.entry(row).or_default().push(*at);
            }
            edges
        };

        DeviationContext {
            epochs: Some(during((end((16, 9, 48)), end((16, 10, 0))), epochs)),
            baskets: Some(during((end((15, 10, 0)), end((15, 10, 0))), baskets)),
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
    fn window_edges_span_every_start_and_every_end_of_both_sides() {
        let ctx = edges(&[], &[]);
        let (epochs, baskets) = (ctx.epochs.unwrap(), ctx.baskets.unwrap());
        let span = |after, to| Span { after, to };

        assert_eq!(epochs.start, span(start((16, 9, 0)), start((16, 11, 10))));
        assert_eq!(epochs.end, span(end((16, 6, 0)), end((16, 11, 10))));
        assert_eq!(baskets.start, span(start((15, 10, 0)), start((16, 11, 10))));
        assert_eq!(baskets.end, span(end((15, 10, 0)), end((16, 11, 10))));
    }

    #[test]
    fn window_edges_reach_a_checkpoint_past_the_squid() {
        let clock = (end((16, 10, 0)), end((16, 10, 10)));

        let edges = WindowEdges::during((end((16, 11, 0)), end((16, 12, 0))), clock);

        assert_eq!(edges.start.to, start((16, 12, 0)));
        assert_eq!(edges.end.to, end((16, 12, 0)));
    }

    #[test]
    fn split_deviations_an_apy_with_an_epoch_between_two_starts_or_two_ends_is_a_window_edge() {
        let diffs = vec![
            apy(ON_SUBNET, "thirty_day_apy", json!(0.5), json!(0.4)),
            apy(ON_SUBNET, "thirty_day_apy_gross", Value::Null, json!(0.6)),
        ];

        for inside in [
            start((16, 9, 1)),
            start((16, 10, 0)),
            start((16, 11, 10)),
            end((16, 6, 1)),
            end((16, 10, 0)),
            end((16, 11, 10)),
        ] {
            assert_eq!(
                split_deviations(diffs.clone(), &edges(&[(ON_SUBNET, inside)], &[])),
                (vec![], vec![window_edge(ON_SUBNET)]),
                "{inside}"
            );
        }
    }

    #[test]
    fn split_deviations_an_apy_with_an_epoch_in_every_window_or_in_none_stays_a_difference() {
        let diffs = vec![apy(ON_SUBNET, "thirty_day_apy", json!(0.5), json!(0.4))];

        for outside in [
            start((16, 9, 0)),
            start((16, 11, 11)),
            end((16, 6, 0)),
            end((16, 11, 11)),
        ] {
            assert_eq!(
                split_deviations(diffs.clone(), &edges(&[(ON_SUBNET, outside)], &[])),
                (diffs.clone(), vec![]),
                "{outside}"
            );
        }
    }

    #[test]
    fn split_deviations_a_snapshot_counts_after_our_old_checkpoint_and_not_at_it() {
        let diffs = vec![apy(ON_ROOT, "thirty_day_apy", Value::Null, json!(0.1))];

        for at_our_boundary in [start((15, 10, 0)), end((15, 10, 0))] {
            assert_eq!(
                split_deviations(diffs.clone(), &edges(&[], &[(ON_ROOT, at_our_boundary)])),
                (diffs.clone(), vec![]),
                "{at_our_boundary}"
            );
        }
        for after_it in [start((15, 10, 1)), end((15, 10, 1)), end((16, 10, 0))] {
            assert_eq!(
                split_deviations(diffs.clone(), &edges(&[], &[(ON_ROOT, after_it)])),
                (vec![], vec![window_edge(ON_ROOT)]),
                "{after_it}"
            );
        }
    }

    #[test]
    fn split_deviations_an_epoch_of_another_row_makes_no_window_edge() {
        let diffs = vec![apy(ON_SUBNET, "thirty_day_apy", json!(0.5), json!(0.4))];
        let other_row = edges(&[("netuid=5 hotkey=5G", end((16, 10, 0)))], &[]);
        let mut other_route = WindowEdges::during(
            (end((16, 9, 48)), end((16, 10, 0))),
            (end((16, 10, 0)), end((16, 10, 10))),
        );
        other_route.ts.insert(
            ("validator_subnets", ON_SUBNET.to_owned()),
            vec![end((16, 10, 0))],
        );
        let other_route = DeviationContext {
            epochs: Some(other_route),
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
    fn split_deviations_a_root_row_uses_the_baskets_edges_and_a_subnet_row_the_epochs() {
        let root = vec![apy(ON_ROOT, "thirty_day_apy", Value::Null, json!(0.1))];
        let subnet = vec![apy(ON_SUBNET, "thirty_day_apy", json!(0.5), json!(0.4))];
        // 15:30 is past the end of our `baskets` window and before any end of an `epochs` one.
        let only_baskets = end((15, 30, 0));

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
            split_deviations(diffs.clone(), &edges(&[(ON_SUBNET, end((16, 10, 0)))], &[])),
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

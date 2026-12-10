//! A run's reports as text, or as one JSON line.

use super::compare::Diff;
use super::deviation::Deviation;
use super::{At, Outcome, RouteReport};
use bt_domain::BlockNumber;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

/// The number of differences over every route.
pub fn total(reports: &[RouteReport]) -> usize {
    reports.iter().map(|r| r.diffs().len()).sum()
}

fn deviations(reports: &[RouteReport]) -> usize {
    reports.iter().map(|r| r.deviations().len()).sum()
}

fn skipped(reports: &[RouteReport]) -> usize {
    reports.iter().filter(|r| r.skip().is_some()).count()
}

fn count(n: usize, one: &str, many: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    }
}

fn counts(diffs: usize, deviations: usize) -> String {
    format!(
        "{}, {}",
        count(diffs, "difference", "differences"),
        count(deviations, "documented deviation", "documented deviations"),
    )
}

/// One line per route, each difference and deviation under it, then the total.
pub fn render_text(reports: &[RouteReport]) -> String {
    let mut out = String::new();
    for report in reports {
        let route = report.route;
        match &report.outcome {
            Outcome::Skipped(skip) => out.push_str(&format!("{route}: skipped, {skip}\n")),
            Outcome::Compared {
                at,
                diffs,
                deviations,
            } => {
                let counts = counts(diffs.len(), deviations.len());
                out.push_str(&match *at {
                    At::Aligned(block) => format!("{route}: aligned at block {block}, {counts}\n"),
                    At::Unaligned => format!("{route}: no aligned block, {counts}\n"),
                    At::Snapshot(block) => format!("{route}: snapshot {block}, {counts}\n"),
                    At::Requests {
                        snapshot,
                        requests,
                        seed,
                    } => {
                        let requests = count(requests, "request", "requests");
                        let seed = seed.map_or(String::new(), |seed| format!(", seed {seed}"));
                        format!("{route}: snapshot {snapshot}, {requests}, {counts}{seed}\n")
                    }
                });
                for diff in diffs {
                    out.push_str(&format!("  {diff}\n"));
                }
                for deviation in deviations {
                    out.push_str(&format!("  {deviation}\n"));
                }
            }
        }
    }
    out.push_str(&format!(
        "total: {}",
        counts(total(reports), deviations(reports))
    ));
    match skipped(reports) {
        0 => out.push('\n'),
        n => out.push_str(&format!(", {} skipped\n", count(n, "route", "routes"))),
    }

    out
}

/// One run as one line of JSON, with the `seed` its hotkeys were sampled with. An error counts
/// as one difference, so that a failed run never reads as a clean one.
pub fn render_json(
    at: DateTime<Utc>,
    seed: u64,
    reports: &anyhow::Result<Vec<RouteReport>>,
) -> String {
    #[derive(Serialize)]
    struct Line<'a> {
        at: String,
        seed: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        routes: Vec<RouteLine>,
        differences: usize,
        diffs: Vec<&'a Diff>,
        deviations: usize,
        documented: Vec<&'a Deviation>,
        skipped: usize,
    }
    #[derive(Serialize)]
    struct RouteLine {
        route: &'static str,
        aligned: Option<BlockNumber>,
        #[serde(skip_serializing_if = "Option::is_none")]
        requests: Option<usize>,
        differences: usize,
        deviations: usize,
        skipped: Option<String>,
    }

    let at = at.to_rfc3339_opts(SecondsFormat::Secs, true);
    let line = match reports {
        Ok(reports) => Line {
            at: at.clone(),
            seed,
            error: None,
            routes: reports
                .iter()
                .map(|r| RouteLine {
                    route: r.route,
                    aligned: r.block(),
                    requests: r.requests(),
                    differences: r.diffs().len(),
                    deviations: r.deviations().len(),
                    skipped: r.skip().map(|skip| skip.to_string()),
                })
                .collect(),
            differences: total(reports),
            diffs: reports.iter().flat_map(|r| r.diffs()).collect(),
            deviations: deviations(reports),
            documented: reports.iter().flat_map(|r| r.deviations()).collect(),
            skipped: skipped(reports),
        },
        Err(err) => Line {
            at: at.clone(),
            seed,
            error: Some(format!("{err:#}")),
            routes: Vec::new(),
            differences: 1,
            diffs: Vec::new(),
            deviations: 0,
            documented: Vec::new(),
            skipped: 0,
        },
    };

    serde_json::to_string(&line).unwrap_or_else(|err| {
        serde_json::json!({
            "at": at,
            "seed": seed,
            "error": format!("cannot write the report: {err}"),
            "differences": 1,
        })
        .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat_diff::compare::Reply;
    use crate::compat_diff::snapshot::{Position, Skip};
    use chrono::TimeZone;

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2025, 11, 12, 16, 0, 0).unwrap()
    }

    fn compared(route: &'static str, at: At, diffs: Vec<Diff>) -> RouteReport {
        RouteReport {
            route,
            outcome: Outcome::Compared {
                at,
                diffs,
                deviations: Vec::new(),
            },
        }
    }

    fn closed() -> RouteReport {
        RouteReport {
            route: "validators",
            outcome: Outcome::Skipped(Skip::Closed(Position {
                checkpoint: BlockNumber::new(9_491_300),
                head: BlockNumber::new(9_491_310),
            })),
        }
    }

    #[test]
    fn renders_a_clean_run_as_text() {
        let reports = [
            compared("pools", At::Aligned(BlockNumber::new(11)), Vec::new()),
            compared(
                "validators",
                At::Snapshot(BlockNumber::new(9_491_300)),
                Vec::new(),
            ),
            compared(
                "subnet_identities",
                At::Snapshot(BlockNumber::new(9_491_300)),
                Vec::new(),
            ),
        ];

        assert_eq!(
            render_text(&reports),
            "pools: aligned at block 11, 0 differences, 0 documented deviations\n\
             validators: snapshot 9491300, 0 differences, 0 documented deviations\n\
             subnet_identities: snapshot 9491300, 0 differences, 0 documented deviations\n\
             total: 0 differences, 0 documented deviations\n"
        );
    }

    #[test]
    fn renders_a_skipped_route_and_counts_it_in_the_total() {
        let reports = [
            compared("pools", At::Aligned(BlockNumber::new(11)), Vec::new()),
            closed(),
        ];

        assert_eq!(
            render_text(&reports),
            "pools: aligned at block 11, 0 differences, 0 documented deviations\n\
             validators: skipped, no snapshot window, checkpoint at block 9491300, head at block 9491310\n\
             total: 0 differences, 0 documented deviations, 1 route skipped\n"
        );
    }

    #[test]
    fn renders_a_clean_run_as_one_json_line() {
        let reports = Ok(vec![compared(
            "pools",
            At::Aligned(BlockNumber::new(11)),
            Vec::new(),
        )]);

        assert_eq!(
            render_json(at(), 7, &reports),
            concat!(
                r#"{"at":"2025-11-12T16:00:00Z","seed":7,"routes":[{"route":"pools","aligned":11,"differences":0,"deviations":0,"skipped":null}],"#,
                r#""differences":0,"diffs":[],"deviations":0,"documented":[],"skipped":0}"#,
            )
        );
    }

    #[test]
    fn renders_each_kind_of_difference_in_json() {
        let reports = Ok(vec![compared(
            "pools",
            At::Unaligned,
            vec![
                Diff::Status {
                    route: "pools",
                    key: String::new(),
                    ours: Reply::Rows,
                    theirs: Reply::Http(500),
                },
                Diff::Unaligned { route: "pools" },
                Diff::Order {
                    route: "pools",
                    key: "netuid=1".to_owned(),
                    ours: 1,
                    theirs: 2,
                },
            ],
        )]);

        assert_eq!(
            render_json(at(), 7, &reports),
            concat!(
                r#"{"at":"2025-11-12T16:00:00Z","seed":7,"routes":[{"route":"pools","aligned":null,"differences":3,"deviations":0,"skipped":null}],"differences":3,"#,
                r#""diffs":[{"kind":"status","route":"pools","key":"","ours":"rows","theirs":{"http":500}},"#,
                r#"{"kind":"unaligned","route":"pools"},"#,
                r#"{"kind":"order","route":"pools","key":"netuid=1","ours":1,"theirs":2}],"#,
                r#""deviations":0,"documented":[],"skipped":0}"#,
            )
        );
    }

    #[test]
    fn a_failed_run_counts_as_a_difference_in_json() {
        let reports = Err(anyhow::anyhow!("database error"));

        assert_eq!(
            render_json(at(), 7, &reports),
            concat!(
                r#"{"at":"2025-11-12T16:00:00Z","seed":7,"error":"database error","routes":[],"differences":1,"diffs":[],"#,
                r#""deviations":0,"documented":[],"skipped":0}"#,
            )
        );
    }
}

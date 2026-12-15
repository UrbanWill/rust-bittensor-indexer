use crate::ingest::start_ingest;
use crate::testing::{ingest_config, recorded};
use bt_api::AppState;
use bt_domain::BlockNumber;
use bt_test_support::ingest::{self as support, within};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const OBSERVABILITY: &str = include_str!("../../../docs/design/07-observability.md");
const DASHBOARD: &str = include_str!("../../../deploy/grafana/dashboards/indexer.json");
const ALERTS: &str = include_str!("../../../deploy/prometheus/alerts.yaml");
const QUERIES: &str = include_str!("../../../deploy/postgres-exporter/queries.yaml");

/// The prefix of the metrics that the custom queries of `postgres_exporter` export.
const EXPORTER: &str = "timescaledb_hypertable_";

fn names_in(text: &str, prefix: &str) -> BTreeSet<String> {
    text.match_indices(prefix)
        .filter(|(at, _)| {
            let before = text[..*at].chars().next_back();
            !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        })
        .map(|(at, _)| {
            text[at..]
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
                .collect()
        })
        .collect()
}

fn documented(prefix: &str) -> BTreeSet<String> {
    let start = OBSERVABILITY.find("## Export these metrics").unwrap();
    let end = OBSERVABILITY.find("### Release 2").unwrap();
    let row = format!("| `{prefix}");
    OBSERVABILITY[start..end]
        .lines()
        .filter_map(|line| line.strip_prefix(row.as_str()))
        .map(|rest| format!("{prefix}{}", rest.split('`').next().unwrap()))
        .collect()
}

/// `<query>_<column>` for each `GAUGE` column of the exporter's queries file.
fn queried_by_exporter() -> BTreeSet<String> {
    let (mut query, mut column) = ("", "");
    let mut names = BTreeSet::new();
    for line in QUERIES.lines() {
        if let Some(key) = line
            .strip_suffix(':')
            .filter(|key| !key.starts_with([' ', '#']))
        {
            query = key;
        } else if let Some(key) = line
            .trim()
            .strip_prefix("- ")
            .and_then(|key| key.strip_suffix(':'))
        {
            column = key;
        } else if line.trim() == "usage: GAUGE" {
            names.insert(format!("{query}_{column}"));
        }
    }
    names
}

/// The alert names that an expression reads from Prometheus' `ALERTS` series.
fn alerts_in(expr: &str) -> Vec<&str> {
    expr.split("ALERTS{alertname=~\"")
        .skip(1)
        .flat_map(|rest| rest.split('"').next().unwrap().split('|'))
        .collect()
}

fn exported(rendered: &str) -> BTreeSet<String> {
    rendered
        .lines()
        .filter_map(|line| line.strip_prefix("# TYPE "))
        .filter_map(|line| line.split(' ').next())
        .map(str::to_owned)
        .collect()
}

fn metric_of(series: &str) -> &str {
    ["_bucket", "_sum", "_count"]
        .iter()
        .find_map(|suffix| series.strip_suffix(suffix))
        .unwrap_or(series)
}

#[tokio::test]
async fn a_short_run_exports_every_documented_metric_and_no_other() {
    let recorder = bt_telemetry::exporter().unwrap().build_recorder();
    let rendered = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    let (store, url) = support::db::migrated().await;
    let config = ingest_config(&url, &[("BT_JOBS__PRICES__START", "head")]);
    let token = CancellationToken::new();

    let source = recorded();
    let started = start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await;
    let (_lock, supervisor) = started.unwrap();
    let committed_the_head = async {
        while store.checkpoint("prices").await.unwrap().last_block < BlockNumber::new(9_490_003) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    within(committed_the_head).await;
    let state = AppState::new(store.clone(), store.clone(), Default::default());
    tokio::spawn(bt_api::refresh_gauges(state.clone(), token.clone()));
    for path in ["/healthz", "/v1/subnets"] {
        let request = axum::http::Request::get(path)
            .body(axum::body::Body::empty())
            .unwrap();
        let answer = bt_api::router(state.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(answer.status(), axum::http::StatusCode::OK, "{path}");
    }
    within(async {
        while !rendered.render().contains("bt_api_ready") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let text = rendered.render();
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    let documented = documented("bt_");
    let exported = exported(&text);
    let missing: Vec<_> = documented.difference(&exported).collect();
    let undocumented: Vec<_> = exported.difference(&documented).collect();
    assert!(
        missing.is_empty(),
        "documented and not exported: {missing:?}"
    );
    assert!(
        undocumented.is_empty(),
        "exported and not documented: {undocumented:?}"
    );
    assert!(!text.contains(" summary"), "{text}");
    let build = format!(
        "bt_build_info{{version=\"{}\",commit=\"{}\"}} 1",
        env!("CARGO_PKG_VERSION"),
        crate::COMMIT
    );
    assert!(text.contains(&build), "{build}\n{text}");
    assert!(
        crate::COMMIT.len() == 12 || crate::COMMIT == "unknown",
        "{}",
        crate::COMMIT
    );
}

#[test]
fn every_dashboard_panel_queries_documented_metrics() {
    let documented: BTreeSet<String> = documented("bt_")
        .into_iter()
        .chain(documented(EXPORTER))
        .collect();
    let rules: BTreeSet<&str> = ALERTS
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- alert: "))
        .collect();
    let dashboard: serde_json::Value = serde_json::from_str(DASHBOARD).unwrap();
    let panels = dashboard["panels"].as_array().unwrap();
    let queried: Vec<&serde_json::Value> = panels
        .iter()
        .filter(|panel| panel["type"] != "row")
        .collect();

    assert!(queried.len() > 5, "{} panels", queried.len());
    assert!(rules.len() > 5, "{rules:?}");
    for panel in queried {
        let title = &panel["title"];
        assert_eq!(panel["datasource"]["uid"], "prometheus", "{title}");
        let targets = panel["targets"].as_array().unwrap();
        assert!(!targets.is_empty(), "{title} has no query");
        for target in targets {
            let expr = target["expr"].as_str().unwrap();
            let mut names = names_in(expr, "bt_");
            names.extend(names_in(expr, EXPORTER));
            let alerts = alerts_in(expr);
            assert!(!names.is_empty() || !alerts.is_empty(), "{title}: {expr}");
            for name in &names {
                assert!(documented.contains(metric_of(name)), "{title}: {name}");
            }
            for alert in &alerts {
                assert!(rules.contains(alert), "{title}: {alert} is not a rule");
            }
        }
    }
}

#[test]
fn the_documented_exporter_metrics_are_those_of_its_queries() {
    let queried = queried_by_exporter();

    assert!(queried.len() > 5, "{queried:?}");
    assert_eq!(documented(EXPORTER), queried);
}

#[test]
fn every_alert_reads_documented_metrics() {
    let documented = documented("bt_");
    let read = names_in(ALERTS, "bt_");

    assert!(read.len() > 5, "{read:?}");
    for name in &read {
        assert!(documented.contains(metric_of(name)), "{name}");
    }
}

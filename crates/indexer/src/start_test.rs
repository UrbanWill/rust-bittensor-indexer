#![allow(clippy::unwrap_used, clippy::result_large_err)]
//! The start of `ingest` against recorded blocks and a test database: the lines it logs.

#[path = "../../ingest/tests/support/mod.rs"]
mod support;

use super::*;
use bt_chain::FixtureSource;
use bt_domain::Mode;
use std::collections::BTreeSet;
use std::path::Path;
use support::{Events, within};
use tower::ServiceExt;

const CASES: [&str; 3] = [
    "prices_head_9490001",
    "prices_head_9490002",
    "prices_head_9490003",
];

/// The first words of each line the start logs. The tasks that the start spawns log lines of
/// their own, in between.
const START_STEPS: [&str; 6] = [
    "message=ingest starting ",
    "message=took the ingest lock ",
    "message=connected to the database",
    "message=connected to the node ",
    "message=read the finalized head ",
    "message=started a job ",
];

fn ingest_config(database_url: &str, vars: &[(&str, &str)]) -> config::Ingest {
    let mut loaded = None;
    figment::Jail::expect_with(|jail| {
        jail.set_env("BT_CHAIN__URLS", "wss://node.invalid/s3cr3t");
        jail.set_env("BT_DATABASE__URL", database_url);
        for (name, value) in vars {
            jail.set_env(name, value);
        }
        loaded = Some(config::load::<config::Ingest>().map_err(|err| *err)?);
        Ok(())
    });
    loaded.unwrap()
}

fn recorded() -> FixtureSource {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    FixtureSource::load(&fixtures, &CASES).unwrap()
}

#[tokio::test]
async fn a_start_logs_each_step_and_then_each_job_in_order() {
    let (_store, url) = support::test_db_with_url().await;
    let config = ingest_config(&url, &[]);
    let (events, _recording) = Events::record();
    let token = CancellationToken::new();

    log_start("ingest", &config);
    let source = recorded();
    let started = start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await;
    let (_lock, supervisor) = started.unwrap();
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    let lines: Vec<String> = events
        .all()
        .into_iter()
        .filter(|event| START_STEPS.iter().any(|step| event.starts_with(step)))
        .collect();
    let (settings, steps) = lines.split_first().unwrap();
    assert!(
        settings.starts_with(
            "message=ingest starting version=\"0.1.0\" command=\"ingest\" settings=Ingest { "
        ),
        "{settings}"
    );
    for secret in ["s3cr3t", "node.invalid", url.as_str()] {
        assert!(!settings.contains(secret), "{settings}");
    }
    assert_eq!(
        steps,
        [
            "message=took the ingest lock ",
            "message=connected to the database, whose schema version matches ",
            "message=connected to the node ",
            "message=read the finalized head block=9490003 spec=490 ",
            "message=started a job worker=\"prices\" interval_blocks=1 \
             history=Window(172800s) start_block=9468403 last_block=9468402 mode=backfill ",
            "message=started a job worker=\"validators\" interval_blocks=100 history=Latest \
             start_block=9490000 last_block=9489999 mode=backfill ",
            "message=started a job worker=\"epochs\" interval_blocks=1 \
             history=Window(2678400s) start_block=9259603 last_block=9259602 mode=backfill ",
            "message=started a job worker=\"baskets\" interval_blocks=500 \
             history=Window(2678400s) start_block=9260000 last_block=9259999 mode=backfill ",
            "message=started a job worker=\"identities\" interval_blocks=100 history=Latest \
             start_block=9490000 last_block=9489999 mode=backfill ",
        ]
    );
}

const OBSERVABILITY: &str = include_str!("../../../docs/design/07-observability.md");
const DASHBOARD: &str = include_str!("../../../deploy/grafana/dashboards/indexer.json");
const ALERTS: &str = include_str!("../../../deploy/prometheus/alerts.yaml");

/// Each metric name that `text` holds, such as `bt_rpc_request_seconds` in an expression.
fn names_in(text: &str) -> BTreeSet<String> {
    text.match_indices("bt_")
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

/// The metrics that the tables of "Export these metrics" list, without those of release 2.
fn documented() -> BTreeSet<String> {
    let start = OBSERVABILITY.find("## Export these metrics").unwrap();
    let end = OBSERVABILITY.find("### Release 2").unwrap();
    OBSERVABILITY[start..end]
        .lines()
        .filter_map(|line| line.strip_prefix("| `bt_"))
        .map(|rest| format!("bt_{}", rest.split('`').next().unwrap()))
        .collect()
}

/// The name of each metric that the exporter renders.
fn exported(rendered: &str) -> BTreeSet<String> {
    rendered
        .lines()
        .filter_map(|line| line.strip_prefix("# TYPE "))
        .filter_map(|line| line.split(' ').next())
        .map(str::to_owned)
        .collect()
}

/// A series name with the suffix of a histogram's series taken off.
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
    let (store, url) = support::test_db_with_url().await;
    let config = ingest_config(&url, &[]);
    let token = CancellationToken::new();
    // `prices` reads the head first, which the recorded blocks hold.
    store
        .create_checkpoint("prices", Mode::Backfill, BlockNumber::new(9_490_003))
        .await
        .unwrap();

    let source = recorded();
    let started = start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await;
    let (_lock, supervisor) = started.unwrap();
    let committed_the_head = async {
        while store.checkpoint("prices").await.unwrap().last_block < BlockNumber::new(9_490_003) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    within(committed_the_head).await;
    let state = AppState::new(store.clone(), store.clone(), Default::default(), None);
    tokio::spawn(bt_api::refresh_ready_gauge(state.clone(), token.clone()));
    let request = axum::http::Request::get("/healthz")
        .body(axum::body::Body::empty())
        .unwrap();
    bt_api::router(state).oneshot(request).await.unwrap();
    within(async {
        while !rendered.render().contains("bt_api_ready") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let text = rendered.render();
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    let documented = documented();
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
}

#[test]
fn every_dashboard_panel_queries_documented_metrics() {
    let documented = documented();
    let dashboard: serde_json::Value = serde_json::from_str(DASHBOARD).unwrap();
    let panels = dashboard["panels"].as_array().unwrap();
    let queried: Vec<&serde_json::Value> = panels
        .iter()
        .filter(|panel| panel["type"] != "row")
        .collect();

    assert!(queried.len() > 5, "{} panels", queried.len());
    for panel in queried {
        let title = &panel["title"];
        assert_eq!(panel["datasource"]["uid"], "prometheus", "{title}");
        let targets = panel["targets"].as_array().unwrap();
        assert!(!targets.is_empty(), "{title} has no query");
        for target in targets {
            let expr = target["expr"].as_str().unwrap();
            let names = names_in(expr);
            assert!(!names.is_empty(), "{title}: {expr}");
            for name in &names {
                assert!(documented.contains(metric_of(name)), "{title}: {name}");
            }
        }
    }
}

#[test]
fn every_alert_reads_documented_metrics() {
    let documented = documented();
    let read = names_in(ALERTS);

    assert!(read.len() > 5, "{read:?}");
    for name in &read {
        assert!(documented.contains(metric_of(name)), "{name}");
    }
}

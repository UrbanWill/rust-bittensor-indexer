#![allow(clippy::unwrap_used, clippy::result_large_err)]
//! The start of `ingest` against recorded blocks and a test database: the lines it logs, the
//! checkpoints it creates, and the starts it refuses.

use super::*;
use crate::ingest::start_ingest;
use crate::lifecycle::log_start;
use crate::serve::run_serve;
use crate::support::{self, Events, within};
use bt_api::AppState;
use bt_chain::FixtureSource;
use bt_chain::VersionTable;
use bt_domain::{BlockNumber, JobName, SpecVersion};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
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
        jail.clear_env();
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

/// The recorded head, block 9,490,003, and its recorded time.
const HEAD: u32 = 9_490_003;
const HEAD_MS: u64 = 1_794_483_780_000;

/// The three recorded blocks over the seeded spec table. Every other block of the table has
/// only a time, 12 s before the block after it, so a window start finds its first block.
fn recorded() -> FixtureSource {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let metadata = |spec: u32| fs::read(fixtures.join(format!("metadata/{spec}.scale"))).unwrap();
    let ms_at = |n: BlockNumber| HEAD_MS - 12_000 * u64::from(HEAD - n.get());
    FixtureSource::load(&fixtures, &CASES)
        .unwrap()
        .with_specs(VersionTable::seed().unwrap())
        .with_metadata(SpecVersion::new(488), metadata(488))
        .with_metadata(SpecVersion::new(475), metadata(475))
        .with_clock(ms_at)
}

/// Starts `ingest` on the recorded blocks with `vars` set, and stops it at once.
async fn start_with(url: &str, vars: &[(&str, &str)]) -> anyhow::Result<()> {
    let config = ingest_config(url, vars);
    let token = CancellationToken::new();
    let source = recorded();
    let (_lock, supervisor) =
        start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await?;
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    Ok(())
}

/// The lines that say a job started or is turned off, in order.
fn job_lines(events: &Events) -> Vec<String> {
    let lines = events.all().into_iter();
    lines
        .filter(|event| {
            event.starts_with("message=started a job ")
                || event.starts_with("message=a job is turned off")
        })
        .collect()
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
    let first = format!(
        "message=ingest starting version=\"0.1.0\" commit={:?} command=\"ingest\" \
         settings=Ingest {{ ",
        crate::COMMIT
    );
    assert!(settings.starts_with(&first), "{settings}");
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
            "message=started a job worker=\"prices\" interval_blocks=1 start=window:2d \
             start_block=9475603 last_block=9475602 mode=backfill ",
            "message=started a job worker=\"validators\" interval_blocks=100 start=head \
             start_block=9490000 last_block=9489999 mode=live ",
            "message=started a job worker=\"epochs\" interval_blocks=1 start=window:31d \
             start_block=9266803 last_block=9266802 mode=backfill ",
            "message=started a job worker=\"baskets\" interval_blocks=500 start=window:31d \
             start_block=9267000 last_block=9266999 mode=backfill ",
            "message=started a job worker=\"identities\" interval_blocks=100 start=head \
             start_block=9490000 last_block=9489999 mode=live ",
        ]
    );
}

/// The default windows on a chain with a block every 12 s: 2 days are 14,400 blocks, and 31
/// days are 223,200.
#[tokio::test]
async fn a_first_start_stores_each_job_s_start_setting_with_the_block_it_gave() {
    let (store, url) = support::test_db_with_url().await;

    start_with(&url, &[("BT_JOBS__PRICES__START", "head")])
        .await
        .unwrap();

    let rows: Vec<(String, String, u32)> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| {
            let start = cp.start.unwrap().to_string();
            (cp.worker, start, cp.start_block.get())
        })
        .collect();
    let row = |worker: &str, start: &str, block| (worker.to_owned(), start.to_owned(), block);
    assert_eq!(
        rows,
        [
            row("baskets", "window:31d", 9_267_000),
            row("epochs", "window:31d", HEAD - 223_200),
            row("identities", "head", 9_490_000),
            row("prices", "head", HEAD),
            row("validators", "head", 9_490_000),
        ]
    );
}

#[tokio::test]
async fn a_changed_start_setting_stops_the_start_and_keeps_the_checkpoint() {
    let (store, url) = support::test_db_with_url().await;
    start_with(&url, &[]).await.unwrap();
    let created = store.checkpoint("prices").await.unwrap();

    let changed = start_with(&url, &[("BT_JOBS__PRICES__START", "head")]).await;

    assert_eq!(
        format!("{:#}", changed.unwrap_err()),
        "cannot set up prices: jobs.prices.start is `head`, and the checkpoint of prices was \
         created with \
         `window:2d`. A start setting takes effect only when a job first runs. To keep the \
         stored history, set jobs.prices.start back to `window:2d`. To start prices again \
         from `head`, stop ingest and run `bt-indexer checkpoint reset prices --yes`"
    );
    assert_eq!(created.start_block, BlockNumber::new(HEAD - 14_400));
    assert_eq!(store.checkpoint("prices").await.unwrap(), created);
}

#[tokio::test]
async fn a_failed_start_names_the_step_that_failed() {
    let (_store, url) = support::test_db_with_url().await;
    let config = ingest_config(&url, &[]);
    let token = CancellationToken::new();

    let refused = async |_table| -> anyhow::Result<FixtureSource> {
        anyhow::bail!("the node refused the connection")
    };
    let failed = start_ingest(&config, &token, refused).await;

    let Err(err) = failed else {
        panic!("a start whose node refuses it started")
    };
    assert_eq!(
        format!("{err:#}"),
        "cannot connect to the node: the node refused the connection"
    );
}

/// The head tracker starts before any job is set up. Here every setup waits for a lock that the
/// test holds on `checkpoint`, and the head row still appears.
#[tokio::test]
async fn the_head_tracker_runs_before_any_job_is_set_up() {
    let (store, url) = support::test_db_with_url().await;
    let config = ingest_config(&url, &[]);
    let token = CancellationToken::new();
    let mut held = store.begin().await.unwrap();
    sqlx::query("LOCK TABLE checkpoint IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();

    let starting = tokio::spawn({
        let token = token.clone();
        async move {
            let source = recorded();
            start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await
        }
    });
    let head = within(async {
        loop {
            if let Some(head) = store.chain_head().await.unwrap() {
                break head;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let set_up_while_held = starting.is_finished();
    held.rollback().await.unwrap();
    let (_lock, supervisor) = within(starting).await.unwrap().unwrap();
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    assert_eq!(head.number, BlockNumber::new(HEAD));
    assert!(
        !set_up_while_held,
        "a job was set up while its row was locked"
    );
    assert_eq!(store.checkpoints().await.unwrap().len(), 5);
}

/// A job's setup reads blocks with the specs of the shared table, which is complete only up to
/// a head the tracker published. Here the tracker cannot publish, because the test holds a lock
/// on `chain_head`, and no job is set up until it can.
#[tokio::test]
async fn no_job_is_set_up_before_the_head_tracker_publishes_a_head() {
    let (store, url) = support::test_db_with_url().await;
    let config = ingest_config(&url, &[]);
    let token = CancellationToken::new();
    let mut held = store.begin().await.unwrap();
    sqlx::query("LOCK TABLE chain_head IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();

    let starting = tokio::spawn({
        let token = token.clone();
        async move {
            let source = recorded();
            start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let set_up_while_held = starting.is_finished();
    held.rollback().await.unwrap();
    let (_lock, supervisor) = within(starting).await.unwrap().unwrap();
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    assert!(
        !set_up_while_held,
        "the jobs were set up before the tracker published a head"
    );
    assert_eq!(store.checkpoints().await.unwrap().len(), 5);
}

/// The operator's way out of a changed setting: `checkpoint reset`, and then the next start
/// takes the new setting.
#[tokio::test]
async fn a_start_after_a_reset_takes_the_new_start_setting() {
    let (store, url) = support::test_db_with_url().await;
    start_with(&url, &[]).await.unwrap();

    checkpoint::reset(&url, "prices", true).await.unwrap();
    start_with(&url, &[("BT_JOBS__PRICES__START", "head")])
        .await
        .unwrap();

    let prices = store.checkpoint("prices").await.unwrap();
    assert_eq!(prices.start, Some(bt_domain::Start::Head));
    assert_eq!(prices.start_block, BlockNumber::new(HEAD));
}

#[tokio::test]
async fn a_disabled_job_does_not_start_and_is_recorded_as_off() {
    let (store, url) = support::test_db_with_url().await;
    let (events, _recording) = Events::record();
    let off = [
        ("BT_JOBS__EPOCHS__ENABLED", "false"),
        ("BT_JOBS__BASKETS__ENABLED", "false"),
    ];

    start_with(&url, &off).await.unwrap();

    let started: Vec<String> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| cp.worker)
        .collect();
    assert_eq!(started, ["identities", "prices", "validators"]);
    assert_eq!(
        store.disabled_jobs().await.unwrap(),
        [JobName::Baskets, JobName::Epochs]
    );
    let lines: Vec<String> = job_lines(&events)
        .iter()
        .map(|line| line.split(" interval_blocks").next().unwrap().to_owned())
        .collect();
    assert_eq!(
        lines,
        [
            "message=started a job worker=\"prices\"",
            "message=started a job worker=\"validators\"",
            "message=a job is turned off by its `enabled` setting, and does not start \
             worker=\"epochs\" ",
            "message=a job is turned off by its `enabled` setting, and does not start \
             worker=\"baskets\" ",
            "message=started a job worker=\"identities\"",
        ]
    );
}

#[tokio::test]
async fn a_job_turned_on_again_starts_and_is_no_longer_recorded_as_off() {
    let (store, url) = support::test_db_with_url().await;
    start_with(&url, &[("BT_JOBS__EPOCHS__ENABLED", "false")])
        .await
        .unwrap();
    let off = store.disabled_jobs().await.unwrap();

    start_with(&url, &[]).await.unwrap();

    assert_eq!(off, [JobName::Epochs]);
    assert_eq!(store.disabled_jobs().await.unwrap(), []);
    assert!(store.checkpoint("epochs").await.is_ok());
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
    // `prices` reads the head first, which the recorded blocks hold.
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
    // A data route sets the metrics of the response cache.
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

/// The settings of `serve` with `read_url` as `database.read_url`.
fn serve_config(read_url: &str) -> config::Serve {
    let mut loaded = None;
    figment::Jail::expect_with(|jail| {
        jail.clear_env();
        jail.set_env("BT_DATABASE__READ_URL", read_url);
        loaded = Some(config::load_serve().map_err(|err| *err)?);
        Ok(())
    });
    loaded.unwrap()
}

/// The URL of `url`'s database for a role that only connects, as `deploy/roles.sql` creates.
async fn reader_url(url: &str) -> String {
    support::db::login_role("bt_test_reader").await;
    support::db::as_role(url, "bt_test_reader")
}

#[tokio::test]
async fn serve_refuses_a_role_that_can_write() {
    let (_store, url) = support::test_db_with_url().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();

    let refused = run_serve(serve_config(&url), listener, CancellationToken::new()).await;

    assert_eq!(
        refused.unwrap_err().to_string(),
        "database.read_url connects as role `postgres`, which can write table \
         `_sqlx_migrations`. `serve` takes a role that only reads, such as the reader of \
         deploy/roles.sql"
    );
}

/// The `application_name` of each session on the database of `store` whose name starts with
/// `bt-indexer`. The test's own pool is named `test`.
async fn sessions(store: &Store) -> Vec<String> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_scalar(
        "SELECT DISTINCT application_name FROM pg_stat_activity \
         WHERE datname = current_database() AND application_name LIKE 'bt-indexer %' \
         ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap()
}

#[tokio::test]
async fn ingest_and_serve_name_each_of_their_sessions() {
    let (ingest_observer, url) = support::test_db_with_url().await;
    let token = CancellationToken::new();
    let source = recorded();
    let config = ingest_config(&url, &[]);
    let (lock, supervisor) = start_ingest(&config, &token, async |_table| anyhow::Ok(source))
        .await
        .unwrap();
    let of_ingest = sessions(&ingest_observer).await;
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;
    drop(lock);

    let (serve_observer, url) = support::test_db_with_url().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let token = CancellationToken::new();
    let serving = tokio::spawn(run_serve(
        serve_config(&reader_url(&url).await),
        listener,
        token.clone(),
    ));
    let of_serve = within(async {
        loop {
            let names = sessions(&serve_observer).await;
            if names.len() == 2 {
                break names;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    token.cancel();
    within(serving).await.unwrap().unwrap();

    assert_eq!(of_ingest, ["bt-indexer ingest", "bt-indexer ingest lock"]);
    assert_eq!(of_serve, ["bt-indexer serve", "bt-indexer serve ops"]);
}

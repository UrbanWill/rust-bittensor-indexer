#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `GET /status`, `GET /healthz`, `GET /readyz`, and the gauges `bt_api_ready` and
//! `bt_history_seconds`, against a real database.

use bt_test_support::api as support;

use axum::http::StatusCode;
use bt_api::{ApiConfig, AppState, OPS_DB_CONNECTIONS, refresh_gauges, router};
use bt_domain::{BlockNumber, Head, Timestamp};
use bt_store::{PoolSettings, Store};
use chrono::{DateTime, Utc};
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use serde_json::Value;
use std::net::TcpListener;
use std::time::Duration;
use support::{caught_up, db, no_database};
use tokio_util::sync::CancellationToken;

fn state(store: Store) -> AppState {
    support::state(store, ApiConfig::default())
}

async fn get(store: Store, path: &str) -> (StatusCode, String) {
    get_from(router(state(store)), path).await
}

async fn get_from(app: axum::Router, path: &str) -> (StatusCode, String) {
    let answer = support::get(app, path).await;

    (answer.status, answer.body)
}

fn time(rfc3339: &str) -> DateTime<Utc> {
    rfc3339.parse().unwrap()
}

async fn insert_checkpoint(
    store: &Store,
    worker: &str,
    (start, last, target): (i32, i32, i32),
    last_block_ts: &str,
    blocks_per_sec: f32,
    updated_at: &str,
) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checkpoint \
             (worker, start_block, last_block, last_block_ts, target_block, blocks_per_sec, \
              updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(worker)
    .bind(start)
    .bind(last)
    .bind(time(last_block_ts))
    .bind(target)
    .bind(blocks_per_sec)
    .bind(time(updated_at))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn execute(store: &Store, sql: &str) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(sql).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// `prices` runs, has a start setting, and holds 2 days of history. `identities` ran before
/// and is turned off, and `baskets` is turned off and never ran. `newer-job` is a row of a job
/// this binary lacks. A row with no time for its first block has no `history_seconds`.
#[tokio::test]
async fn status_lists_every_worker() {
    let (store, _) = db::migrated().await;
    store
        .upsert_chain_head(&Head {
            number: BlockNumber::new(9_491_345),
            ts: Timestamp(time("2026-11-12T16:10:12Z")),
        })
        .await
        .unwrap();
    insert_checkpoint(
        &store,
        "prices",
        (9_469_262, 9_491_343, 9_491_345),
        "2026-11-12T16:09:48Z",
        0.1,
        "2026-11-12T16:10:08Z",
    )
    .await;
    insert_checkpoint(
        &store,
        "newer-job",
        (9_260_462, 9_450_000, 9_491_345),
        "2026-11-06T22:21:36Z",
        21.9,
        "2026-11-12T16:10:11.250Z",
    )
    .await;
    insert_checkpoint(
        &store,
        "identities",
        (9_480_000, 9_485_000, 9_485_010),
        "2026-11-11T19:02:36Z",
        0.0,
        "2026-11-11T19:02:40Z",
    )
    .await;
    execute(
        &store,
        "UPDATE checkpoint SET start_setting = 'window:2d', start_block_ts = '2026-11-10T16:09:48Z' \
         WHERE worker = 'prices'",
    )
    .await;
    store
        .set_jobs_enabled(&[("prices", true), ("identities", false), ("baskets", false)])
        .await
        .unwrap();

    let before = Utc::now();
    let (status, body) = get(store, "/status").await;
    let after = Utc::now();

    assert_eq!(status, StatusCode::OK);
    let json: Value = serde_json::from_str(&body).unwrap();
    let mut redacted = body.clone();
    for worker in json["workers"].as_array().unwrap() {
        let age = worker["last_commit_age_seconds"].as_u64().unwrap();
        let committed = time(worker["last_commit_time"].as_str().unwrap());
        let elapsed = |now: DateTime<Utc>| u64::try_from((now - committed).num_seconds()).unwrap();
        let cut_from_the_written_time = 1;
        assert!(
            (elapsed(before) - cut_from_the_written_time..=elapsed(after)).contains(&age),
            "{age}"
        );
        redacted = redacted.replacen(
            &format!(r#""last_commit_age_seconds":{age}"#),
            r#""last_commit_age_seconds":"[age]""#,
            1,
        );
    }
    insta::assert_snapshot!(redacted);
}

#[tokio::test]
async fn status_before_the_first_head_and_commit_has_no_chain_no_block_and_no_lag() {
    let (store, _) = db::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(9_491_345),
            bt_domain::Start::Head,
        )
        .await
        .unwrap();

    let (status, body) = get(store, "/status").await;

    assert_eq!(status, StatusCode::OK);
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["chain"], Value::Null);
    let worker = &json["workers"][0];
    assert_eq!(worker["worker"], "prices");
    for key in [
        "last_block",
        "last_block_time",
        "target_block",
        "lag_blocks",
        "percent_done",
        "eta_seconds",
    ] {
        assert_eq!(worker[key], Value::Null, "{key}");
    }
}

#[tokio::test]
async fn healthz_answers_while_the_database_is_down_and_status_does_not() {
    let store = no_database();

    let (health, _) = get(store.clone(), "/healthz").await;
    let (status, body) = get(store, "/status").await;

    assert_eq!(health, StatusCode::OK);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"database unavailable","status":503,"title":"Service Unavailable","type":"/problems/unavailable"}"#
    );
}

/// `caught_up`, with `epochs` in a backfill 41,345 blocks behind.
async fn backfilling_epochs(store: &Store) {
    caught_up(store).await;
    execute(
        store,
        "UPDATE checkpoint SET start_block = 9260462, last_block = 9450000 \
         WHERE worker = 'epochs'",
    )
    .await;
}

fn readiness_of(status_body: &str) -> (Value, Value) {
    let json: Value = serde_json::from_str(status_body).unwrap();
    let key = |name| json.get(name).cloned().unwrap();
    (key("ready"), key("not_ready"))
}

/// Each worker of a `/status` body with its `history_seconds`, in the order of the body.
fn histories_of(status_body: &str) -> Vec<(String, Value)> {
    let json: Value = serde_json::from_str(status_body).unwrap();
    let workers = json.get("workers").and_then(Value::as_array).unwrap();
    workers
        .iter()
        .map(|w| {
            let worker = w.get("worker").and_then(Value::as_str).unwrap();
            (
                worker.to_owned(),
                w.get("history_seconds").cloned().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn readyz_answers_503_during_a_backfill_and_lists_the_job_in_the_body_and_in_status() {
    let (store, _) = db::migrated().await;
    backfilling_epochs(&store).await;

    let (ready, body) = get(store.clone(), "/readyz").await;
    let (_, status) = get(store, "/status").await;

    assert_eq!(ready, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"epochs: 41345 blocks behind","status":503,"title":"Service Unavailable","type":"/problems/not-ready"}"#
    );
    assert_eq!(
        readiness_of(&status),
        (
            Value::Bool(false),
            serde_json::json!(["epochs: 41345 blocks behind"])
        )
    );
}

/// Every job started 12 hours ago, far short of the 30 days a yield is measured over.
#[tokio::test]
async fn readyz_answers_200_for_jobs_that_follow_the_head_and_status_gives_their_short_history() {
    let (store, _) = db::migrated().await;
    caught_up(&store).await;

    let (ready, body) = get(store.clone(), "/readyz").await;
    let (_, status) = get(store, "/status").await;

    assert_eq!((ready, body.as_str()), (StatusCode::OK, ""));
    assert_eq!(
        readiness_of(&status),
        (Value::Bool(true), serde_json::json!([]))
    );
    let histories = histories_of(&status);
    let histories: Vec<(&str, Option<u64>)> = histories
        .iter()
        .map(|(worker, secs)| (worker.as_str(), secs.as_u64()))
        .collect();
    assert_eq!(
        histories,
        [
            ("baskets", Some(42_000)),
            ("epochs", Some(44_292)),
            ("identities", Some(44_400)),
            ("prices", Some(44_292)),
            ("validators", Some(44_400)),
        ]
    );
}

/// `prices` and `validators` have a row from a start at the head and no commit yet. Their lag
/// is inside the limit, and their tables are empty.
async fn prices_and_validators_before_their_first_commit(store: &Store) {
    caught_up(store).await;
    for (worker, start) in [("prices", 9_491_345), ("validators", 9_491_300)] {
        let sql = format!(
            "UPDATE checkpoint SET start_block = {start}, start_block_ts = NULL, \
                 last_block = {start} - 1, last_block_ts = NULL, target_block = NULL \
             WHERE worker = '{worker}'"
        );
        execute(store, &sql).await;
    }
}

#[tokio::test]
async fn readyz_answers_503_until_each_job_has_committed_a_block() {
    let (store, _) = db::migrated().await;
    prices_and_validators_before_their_first_commit(&store).await;

    let (ready, body) = get(store.clone(), "/readyz").await;
    let (_, status) = get(store, "/status").await;

    assert_eq!(ready, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"prices: no block committed; validators: no block committed","status":503,"title":"Service Unavailable","type":"/problems/not-ready"}"#
    );
    let histories = histories_of(&status);
    assert_eq!(histories[3], ("prices".to_owned(), Value::Null));
    assert_eq!(histories[4], ("validators".to_owned(), Value::Null));
    assert_eq!(histories[1], ("epochs".to_owned(), Value::from(44_292)));
}

/// A newer `ingest` has applied a migration that this binary does not embed.
#[tokio::test]
async fn readyz_answers_503_when_the_database_holds_a_migration_this_binary_lacks() {
    let (store, _) = db::migrated().await;
    caught_up(&store).await;
    let (before, _) = get(store.clone(), "/readyz").await;
    execute(
        &store,
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (999, 'from the future', TRUE, '\\x00', 0)",
    )
    .await;

    let (ready, body) = get(store.clone(), "/readyz").await;
    let (status_code, status) = get(store, "/status").await;

    assert_eq!(before, StatusCode::OK);
    assert_eq!(ready, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"database: migrations do not match this binary","status":503,"title":"Service Unavailable","type":"/problems/not-ready"}"#
    );
    assert_eq!(status_code, StatusCode::OK);
    assert_eq!(
        readiness_of(&status),
        (
            Value::Bool(false),
            serde_json::json!(["database: migrations do not match this binary"])
        )
    );
}

/// A newer binary has applied a migration named additive, which changes nothing this binary
/// reads, so `serve` stays ready through a deploy that migrates first.
#[tokio::test]
async fn readyz_answers_200_when_the_database_holds_a_later_additive_migration() {
    let (store, _) = db::migrated().await;
    caught_up(&store).await;
    execute(
        &store,
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (9001, 'additive subnet note', TRUE, '\\x00', 0)",
    )
    .await;

    let (ready, body) = get(store, "/readyz").await;

    assert_eq!(ready, StatusCode::OK, "{body}");
}

/// `epochs` is far behind and `baskets` has no row, and `ingest` runs neither.
#[tokio::test]
async fn readyz_does_not_count_a_job_that_is_turned_off() {
    let (store, _) = db::migrated().await;
    backfilling_epochs(&store).await;
    execute(&store, "DELETE FROM checkpoint WHERE worker = 'baskets'").await;
    let (with_both_on, body) = get(store.clone(), "/readyz").await;

    store
        .set_jobs_enabled(&[("epochs", false), ("baskets", false)])
        .await
        .unwrap();
    let (with_both_off, _) = get(store.clone(), "/readyz").await;
    let (_, status) = get(store, "/status").await;

    assert_eq!(with_both_on, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"epochs: 41345 blocks behind; baskets: no checkpoint","status":503,"title":"Service Unavailable","type":"/problems/not-ready"}"#
    );
    assert_eq!(with_both_off, StatusCode::OK);
    let json: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(json["ready"], true);
    assert_eq!(json["disabled"], serde_json::json!(["baskets", "epochs"]));
    let enabled: Vec<(&str, bool)> = json["workers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            (
                w["worker"].as_str().unwrap(),
                w["enabled"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        enabled,
        [
            ("epochs", false),
            ("identities", true),
            ("prices", true),
            ("validators", true),
        ]
    );
}

#[tokio::test]
async fn readyz_and_status_answer_200_while_data_requests_hold_every_data_connection() {
    let (ops, url) = db::migrated().await;
    caught_up(&ops).await;
    let settings = PoolSettings {
        acquire_timeout: Duration::from_millis(200),
        ..PoolSettings::api(1)
    };
    let data = Store::connect_lazy(&url, settings).unwrap();
    let _held = support::hold(&data).await;
    let app = router(AppState::new(data, ops, ApiConfig::default()));

    let (pools, _) = get_from(app.clone(), "/v1/subnets").await;
    let (ready, body) = get_from(app.clone(), "/readyz").await;
    let (status, _) = get_from(app, "/status").await;

    assert_eq!(pools, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!((ready, body.as_str()), (StatusCode::OK, ""));
    assert_eq!(status, StatusCode::OK);
}

const OVERLOADED: &str = r#"{"detail":"server overloaded","status":503,"title":"Service Unavailable","type":"/problems/overloaded"}"#;

/// 300 `/status` requests at once on an ops pool of 2, while every read of `checkpoint` waits
/// for a lock. One runs, and the others answer `server overloaded` at once. `/readyz` keeps a
/// connection for its `SELECT 1`, so it answers 200 once the lock is gone.
///
/// The lock stays for longer than the second `/readyz` gives `SELECT 1`. A `/status` that held
/// the last connection through it would turn `/readyz` into a 503.
#[tokio::test]
async fn readyz_answers_200_while_a_flood_of_status_requests_waits_on_the_database() {
    let (admin, url) = db::migrated().await;
    caught_up(&admin).await;
    let config = ApiConfig::default();
    let ops = Store::connect_lazy(&url, config.pool(OPS_DB_CONNECTIONS)).unwrap();
    support::open_connections(&ops, usize::try_from(OPS_DB_CONNECTIONS).unwrap()).await;
    let app = router(AppState::new(admin.clone(), ops, config));
    let mut lock = admin.begin().await.unwrap();
    sqlx::query("LOCK TABLE checkpoint IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let flood: Vec<_> = (0..300)
        .map(|_| tokio::spawn(support::get(app.clone(), "/status")))
        .collect();
    until_a_read_waits_for_a_lock(&admin).await;

    let ready = tokio::spawn(get_from(app, "/readyz"));
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    lock.commit().await.unwrap();
    let (ready, body) = ready.await.unwrap();

    assert_eq!((ready, body.as_str()), (StatusCode::OK, ""));
    let mut answers = (0, 0);
    for request in flood {
        let answer = request.await.unwrap();
        match answer.status {
            StatusCode::OK => answers.0 += 1,
            _ => {
                assert_eq!(answer.body, OVERLOADED);
                assert_eq!(answer.header("retry-after"), Some("1"));
                answers.1 += 1;
            }
        }
    }
    assert_eq!(answers, (1, 299));
}

/// Returns once a session of this database waits for a lock, and fails the test after 30 s.
async fn until_a_read_waits_for_a_lock(admin: &Store) {
    let waiting = async {
        loop {
            let mut tx = admin.begin().await.unwrap();
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            if waiting > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };

    tokio::time::timeout(Duration::from_secs(30), waiting)
        .await
        .expect("no read waits for the lock after 30 s");
}

#[tokio::test]
async fn readyz_before_the_first_head_lists_the_chain() {
    let (store, _) = db::migrated().await;

    let (ready, body) = get(store.clone(), "/readyz").await;
    let (_, status) = get(store, "/status").await;

    assert_eq!(ready, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"chain: no finalized head yet","status":503,"title":"Service Unavailable","type":"/problems/not-ready"}"#
    );
    assert_eq!(
        readiness_of(&status),
        (
            Value::Bool(false),
            serde_json::json!(["chain: no finalized head yet"])
        )
    );
}

#[tokio::test]
async fn readyz_answers_503_within_a_second_when_the_database_does_not_answer() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("postgres://bt:secret@{}/bt", silent.local_addr().unwrap());
    let store = Store::connect_lazy(&url, PoolSettings::api(1)).unwrap();
    let started = std::time::Instant::now();

    let (ready, body) = get(store, "/readyz").await;

    let waited = started.elapsed();
    assert_eq!(ready, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"database: no answer to SELECT 1 within 1 s","status":503,"title":"Service Unavailable","type":"/problems/not-ready"}"#
    );
    assert!(
        (Duration::from_secs(1)..Duration::from_millis(1_500)).contains(&waited),
        "{waited:?}"
    );
}

#[tokio::test]
async fn readyz_answers_503_when_the_database_refuses() {
    let (ready, body) = get(no_database(), "/readyz").await;

    assert_eq!(ready, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"database: unavailable","status":503,"title":"Service Unavailable","type":"/problems/not-ready"}"#
    );
}

/// Each gauge of one snapshot as its name, its `worker` label when it has one, and its value,
/// ordered by name and then by worker.
fn gauges(snapshotter: &Snapshotter) -> Vec<(String, Option<String>, f64)> {
    let mut gauges: Vec<_> = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter_map(|(key, _, _, value)| {
            let DebugValue::Gauge(value) = value else {
                return None;
            };
            let key = key.key();
            let worker = key.labels().find(|label| label.key() == "worker");
            let worker = worker.map(|label| label.value().to_owned());
            Some((key.name().to_owned(), worker, value.into_inner()))
        })
        .collect();
    gauges.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    gauges
}

/// Runs `refresh_gauges` until its first refresh sets `bt_api_ready`, then cancels it, and
/// returns the gauges of that refresh. A snapshot resets the gauges it reads, so the values
/// are taken once.
async fn first_gauges(store: Store) -> Vec<(String, Option<String>, f64)> {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let token = CancellationToken::new();
    let stop = async {
        loop {
            let gauges = gauges(&snapshotter);
            if gauges.iter().any(|(name, _, _)| name == "bt_api_ready") {
                token.cancel();
                return gauges;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };

    let ((), gauges) = tokio::join!(refresh_gauges(state(store), token.clone()), stop);
    gauges
}

fn gauge(name: &str, worker: Option<&str>, value: f64) -> (String, Option<String>, f64) {
    (name.to_owned(), worker.map(str::to_owned), value)
}

#[tokio::test]
async fn the_gauges_give_readiness_and_the_history_of_each_job_and_stop_on_the_token() {
    let (ready, _) = db::migrated().await;
    caught_up(&ready).await;
    let (backfill, _) = db::migrated().await;
    backfilling_epochs(&backfill).await;

    let of_ready = first_gauges(ready).await;
    let of_backfill = first_gauges(backfill).await;

    let with_ready = |ready| {
        [
            gauge("bt_api_ready", None, ready),
            gauge("bt_history_seconds", Some("baskets"), 42_000.0),
            gauge("bt_history_seconds", Some("epochs"), 44_292.0),
            gauge("bt_history_seconds", Some("identities"), 44_400.0),
            gauge("bt_history_seconds", Some("prices"), 44_292.0),
            gauge("bt_history_seconds", Some("validators"), 44_400.0),
        ]
    };
    assert_eq!(of_ready, with_ready(1.0));
    assert_eq!(of_backfill, with_ready(0.0));
}

#[tokio::test]
async fn the_history_gauge_has_no_series_for_a_job_that_has_committed_nothing() {
    let (store, _) = db::migrated().await;
    prices_and_validators_before_their_first_commit(&store).await;

    let gauges = first_gauges(store).await;

    assert_eq!(
        gauges,
        [
            gauge("bt_api_ready", None, 0.0),
            gauge("bt_history_seconds", Some("baskets"), 42_000.0),
            gauge("bt_history_seconds", Some("epochs"), 44_292.0),
            gauge("bt_history_seconds", Some("identities"), 44_400.0),
        ]
    );
}

#[tokio::test]
async fn the_gauges_report_not_ready_and_no_history_when_the_database_refuses() {
    let gauges = first_gauges(no_database()).await;

    assert_eq!(gauges, [gauge("bt_api_ready", None, 0.0)]);
}

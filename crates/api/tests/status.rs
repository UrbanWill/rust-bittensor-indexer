#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `GET /status`, `GET /healthz`, `GET /readyz`, and the `bt_api_ready` gauge, against a real
//! database.

mod support;

use axum::http::StatusCode;
use bt_api::{ApiConfig, AppState, refresh_ready_gauge, router};
use bt_domain::{BlockNumber, Head, Timestamp};
use bt_store::{PoolSettings, Store};
use chrono::{DateTime, Utc};
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use serde_json::Value;
use std::net::TcpListener;
use std::time::Duration;
use support::{caught_up, db, no_database};
use tokio_util::sync::CancellationToken;

/// What `basket_floor` returns for the seeded version table.
const BASKET_FLOOR: Option<BlockNumber> = Some(BlockNumber::new(8_765_684));

fn state(store: Store) -> AppState {
    support::state(store, ApiConfig::default(), BASKET_FLOOR)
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
    (worker, mode): (&str, &str),
    (start, last, target): (i32, i32, i32),
    last_block_ts: &str,
    blocks_per_sec: f32,
    updated_at: &str,
) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checkpoint \
             (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec, \
              updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(worker)
    .bind(mode)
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

/// `prices` runs and has a start setting. `identities` ran before and is turned off, and
/// `baskets` is turned off and never ran. `newer-job` is a row of a job this binary lacks.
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
        ("prices", "live"),
        (9_469_262, 9_491_343, 9_491_345),
        "2026-11-12T16:09:48Z",
        0.1,
        "2026-11-12T16:10:08Z",
    )
    .await;
    insert_checkpoint(
        &store,
        ("newer-job", "backfill"),
        (9_260_462, 9_450_000, 9_491_345),
        "2026-11-06T22:21:36Z",
        21.9,
        "2026-11-12T16:10:11.250Z",
    )
    .await;
    insert_checkpoint(
        &store,
        ("identities", "live"),
        (9_480_000, 9_485_000, 9_485_010),
        "2026-11-11T19:02:36Z",
        0.0,
        "2026-11-11T19:02:40Z",
    )
    .await;
    execute(
        &store,
        "UPDATE checkpoint SET start_setting = 'window:2d' WHERE worker = 'prices'",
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
async fn status_before_the_first_head_has_no_chain_and_no_lag() {
    let (store, _) = db::migrated().await;
    store
        .create_checkpoint(
            "prices",
            bt_domain::Mode::Live,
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
    assert_eq!(worker["last_block"], 9_491_344);
    assert_eq!(worker["last_block_time"], "1970-01-01T00:00:00Z");
    for key in ["lag_blocks", "percent_done", "eta_seconds"] {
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
        r#"{"detail":"database unavailable","status":503,"title":"Service Unavailable","type":"about:blank"}"#
    );
}

/// `caught_up`, with `epochs` in a backfill 41,345 blocks behind.
async fn backfilling_epochs(store: &Store) {
    caught_up(store).await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "UPDATE checkpoint SET mode = 'backfill', last_block = 9450000 WHERE worker = 'epochs'",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

fn readiness_of(status_body: &str) -> (Value, Value) {
    let json: Value = serde_json::from_str(status_body).unwrap();
    let key = |name| json.get(name).cloned().unwrap();
    (key("ready"), key("not_ready"))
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
        r#"{"detail":"epochs: backfill, 41345 blocks behind","status":503,"title":"Service Unavailable","type":"about:blank"}"#
    );
    assert_eq!(
        readiness_of(&status),
        (
            Value::Bool(false),
            serde_json::json!(["epochs: backfill, 41345 blocks behind"])
        )
    );
}

#[tokio::test]
async fn readyz_answers_200_once_every_window_is_covered() {
    let (store, _) = db::migrated().await;
    caught_up(&store).await;

    let (ready, body) = get(store.clone(), "/readyz").await;
    let (_, status) = get(store, "/status").await;

    assert_eq!((ready, body.as_str()), (StatusCode::OK, ""));
    assert_eq!(
        readiness_of(&status),
        (Value::Bool(true), serde_json::json!([]))
    );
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
        r#"{"detail":"epochs: backfill, 41345 blocks behind; baskets: no checkpoint","status":503,"title":"Service Unavailable","type":"about:blank"}"#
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
async fn readyz_and_status_answer_200_while_compat_requests_hold_every_compat_connection() {
    let (ops, url) = db::migrated().await;
    caught_up(&ops).await;
    let settings = PoolSettings {
        acquire_timeout: Duration::from_millis(200),
        ..PoolSettings::api(1)
    };
    let compat = Store::connect(&url, settings).await.unwrap();
    let _held = compat.begin().await.unwrap();
    let app = router(AppState::new(
        compat,
        ops,
        ApiConfig::default(),
        BASKET_FLOOR,
    ));

    let (pools, _) = get_from(app.clone(), "/pools").await;
    let (ready, body) = get_from(app.clone(), "/readyz").await;
    let (status, _) = get_from(app, "/status").await;

    assert_eq!(pools, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!((ready, body.as_str()), (StatusCode::OK, ""));
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn readyz_before_the_first_head_lists_the_chain() {
    let (store, _) = db::migrated().await;

    let (ready, body) = get(store.clone(), "/readyz").await;
    let (_, status) = get(store, "/status").await;

    assert_eq!(ready, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"chain: no finalized head yet","status":503,"title":"Service Unavailable","type":"about:blank"}"#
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
        r#"{"detail":"database: no answer to SELECT 1 within 1 s","status":503,"title":"Service Unavailable","type":"about:blank"}"#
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
        r#"{"detail":"database: unavailable","status":503,"title":"Service Unavailable","type":"about:blank"}"#
    );
}

fn ready_gauge(snapshotter: &Snapshotter) -> Option<f64> {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find_map(|(key, _, _, value)| match value {
            DebugValue::Gauge(v) if key.key().name() == "bt_api_ready" => Some(v.into_inner()),
            _ => None,
        })
}

/// Runs `refresh_ready_gauge` until its first refresh sets the gauge, then cancels it. A
/// snapshot resets the gauge it reads, so the value is taken once.
async fn first_gauge_value(store: Store) -> f64 {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let token = CancellationToken::new();
    let stop = async {
        loop {
            if let Some(value) = ready_gauge(&snapshotter) {
                token.cancel();
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };

    let ((), value) = tokio::join!(refresh_ready_gauge(state(store), token.clone()), stop);
    value
}

#[tokio::test]
async fn the_ready_gauge_is_1_when_ready_and_0_during_a_backfill_and_stops_on_the_token() {
    let (ready, _) = db::migrated().await;
    caught_up(&ready).await;
    let (backfill, _) = db::migrated().await;
    backfilling_epochs(&backfill).await;

    assert_eq!(first_gauge_value(ready).await, 1.0);
    assert_eq!(first_gauge_value(backfill).await, 0.0);
}

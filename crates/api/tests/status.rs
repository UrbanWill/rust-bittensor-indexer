#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `GET /status` and `GET /healthz` through the router, against a real database.

#[path = "../../store/tests/support/mod.rs"]
mod db;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use bt_api::{ApiConfig, AppState, router};
use bt_domain::{BlockNumber, Head, Timestamp};
use bt_store::{PoolSettings, Store};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::net::TcpListener;
use std::time::Duration;
use tower::ServiceExt;

fn app(store: Store) -> axum::Router {
    router(AppState::new(store, ApiConfig::default()))
}

async fn get(store: Store, path: &str) -> (StatusCode, String) {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = app(store).oneshot(request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();

    (status, String::from_utf8(body.to_vec()).unwrap())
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
        .create_checkpoint("prices", bt_domain::Mode::Live, BlockNumber::new(9_491_345))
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
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let url = format!("postgres://bt:secret@{closed}/bt");
    let settings = PoolSettings {
        acquire_timeout: Duration::from_millis(200),
        ..PoolSettings::api(1)
    };
    let store = Store::connect_lazy(&url, settings).unwrap();

    let (health, _) = get(store.clone(), "/healthz").await;
    let (status, body) = get(store, "/status").await;

    assert_eq!(health, StatusCode::OK);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        r#"{"detail":"database unavailable","status":503,"title":"Service Unavailable","type":"about:blank"}"#
    );
}

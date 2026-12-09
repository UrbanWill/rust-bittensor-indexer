//! `GET /v1/subnet-identities`.

use crate::{assert_tda_schema, db, get};
use axum::http::StatusCode;
use bt_store::{PoolSettings, Store};
use std::net::TcpListener;
use std::time::Duration;

/// The rows of `subnet-identities.test.ts:8-19` in the squid.
const SQUID_ROWS: &str = "(64, 'Chutes', 'Serverless compute', 'https://chutes.ai', \
     'https://github.com/chutesai/chutes', 'https://discord.gg/chutes', 'support@chutes.ai', \
     'https://example.com/logo.png', NULL, 9000), \
     (1, 'Apex', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 8900)";

/// A subnet whose owner left every field empty, which the squid's rows lack.
const EMPTY_ROW: &str = "(0, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 100)";

async fn seeded(rows: &[&str]) -> Store {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query(&format!(
        "INSERT INTO subnet_identity \
             (netuid, name, description, url, github_repo, discord, contact, logo_url, additional, \
              updated_block) \
         VALUES {}",
        rows.join(", ")
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    store
}

#[tokio::test]
async fn identities_matches_the_golden_body() {
    let store = seeded(&[SQUID_ROWS]).await;

    let answer = get(store, "/v1/subnet-identities").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    insta::assert_snapshot!(answer.body);
}

#[tokio::test]
async fn identities_passes_the_zod_schema() {
    let store = seeded(&[SQUID_ROWS, EMPTY_ROW]).await;

    let answer = get(store, "/v1/subnet-identities").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_tda_schema("subnet-identities", &answer.body);
}

#[tokio::test]
async fn identities_answers_503_without_cache_control_while_the_database_is_down() {
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let settings = PoolSettings {
        acquire_timeout: Duration::from_millis(200),
        ..PoolSettings::api(1)
    };
    let store =
        Store::connect_lazy(&format!("postgres://bt:secret@{closed}/bt"), settings).unwrap();

    let answer = get(store, "/v1/subnet-identities").await;

    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        answer.body,
        r#"{"detail":"database unavailable","status":503,"title":"Service Unavailable","type":"about:blank"}"#
    );
    assert_eq!(answer.header("retry-after"), Some("1"));
    assert_eq!(answer.header("cache-control"), None);
}

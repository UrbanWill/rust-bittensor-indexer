//! `GET /v1/subnet-identities`.

use crate::support::no_database;
use crate::{db, get};
use axum::http::StatusCode;
use bt_store::Store;

/// A subnet with every field but `additional` set, and one with a name alone.
const ROWS: &str = "(64, 'Chutes', 'Serverless compute', 'https://chutes.ai', \
     'https://github.com/chutesai/chutes', 'https://discord.gg/chutes', 'support@chutes.ai', \
     'https://example.com/logo.png', NULL, 9000), \
     (1, 'Apex', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 8900)";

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
async fn identities_lists_each_subnet_by_netuid_with_null_for_a_field_never_set() {
    let store = seeded(&[ROWS]).await;

    let answer = get(store, "/v1/subnet-identities").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    insta::assert_snapshot!(answer.body);
}

#[tokio::test]
async fn identities_answers_503_without_cache_control_while_the_database_is_down() {
    let answer = get(no_database(), "/v1/subnet-identities").await;

    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        answer.body,
        r#"{"detail":"database unavailable","status":503,"title":"Service Unavailable","type":"about:blank"}"#
    );
    assert_eq!(answer.header("retry-after"), Some("1"));
    assert_eq!(answer.header("cache-control"), None);
}

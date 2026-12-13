//! The envelope of every data route, and the `as_of` in it.

use crate::support::{caught_up, pools, unranked_validator};
use crate::{db, get};
use axum::http::StatusCode;
use bt_store::Store;
use serde_json::{Value, json};

const SUBNET_7: &str = "/v1/subnets/7/stakes";
const ROOT: &str = "/v1/subnets/0/stakes";
const HOTKEY: &str = "/v1/validators/5C7LYpP2ZH3tpKbvVvwiVe54AapxErdPBbvkYhe6y9ZBkqWt/stakes";

fn as_of(body: &str) -> Value {
    let body: Value = serde_json::from_str(body).unwrap();
    body.get("as_of").unwrap().clone()
}

async fn execute(store: &Store, statement: &str) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(statement).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// `caught_up` leaves `prices` and `epochs` at block 9,491,345, `validators` and `identities` at
/// 9,491,300, and `baskets` at 9,491,000.
#[tokio::test]
async fn as_of_names_each_job_the_answer_reads_and_takes_the_oldest_of_them() {
    let (store, _) = db::migrated().await;
    caught_up(&store).await;
    pools(&store, &[7]).await;
    unranked_validator(&store, 2).await;
    let at_the_head = json!({"block": 9_491_345, "time": "2026-11-12T16:10:12Z"});
    let every_100 = json!({"block": 9_491_300, "time": "2026-11-12T16:01:12Z"});
    let every_500 = json!({"block": 9_491_000, "time": "2026-11-12T15:01:12Z"});

    for (path, want) in [
        (
            "/v1/subnets",
            json!({"block": 9_491_300, "time": "2026-11-12T16:01:12Z", "sources": {
                "prices": at_the_head, "epochs": at_the_head, "identities": every_100}}),
        ),
        (
            "/v1/validators",
            json!({"block": 9_491_300, "time": "2026-11-12T16:01:12Z", "sources": {
                "validators": every_100}}),
        ),
        (
            SUBNET_7,
            json!({"block": 9_491_300, "time": "2026-11-12T16:01:12Z", "sources": {
                "validators": every_100, "epochs": at_the_head, "prices": at_the_head}}),
        ),
        (
            ROOT,
            json!({"block": 9_491_000, "time": "2026-11-12T15:01:12Z", "sources": {
                "validators": every_100, "baskets": every_500}}),
        ),
        (
            HOTKEY,
            json!({"block": 9_491_000, "time": "2026-11-12T15:01:12Z", "sources": {
                "validators": every_100, "epochs": at_the_head, "baskets": every_500,
                "prices": at_the_head}}),
        ),
    ] {
        let answer = get(store.clone(), path).await;

        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(as_of(&answer.body), want, "{path}");
    }
}

#[tokio::test]
async fn every_list_is_an_object_with_its_rows_its_as_of_and_a_null_cursor() {
    let (store, _) = db::migrated().await;
    pools(&store, &[7]).await;
    unranked_validator(&store, 2).await;

    for path in ["/v1/subnets", "/v1/validators", SUBNET_7, ROOT, HOTKEY] {
        let answer = get(store.clone(), path).await;

        let body: Value = serde_json::from_str(&answer.body).unwrap();
        let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["as_of", "data", "next_cursor"], "{path}");
        assert!(body.get("data").is_some_and(Value::is_array), "{path}");
        assert_eq!(body.get("next_cursor"), Some(&Value::Null), "{path}");
    }
}

#[tokio::test]
async fn as_of_is_null_for_a_job_that_has_committed_no_block() {
    let (store, _) = db::migrated().await;

    let before_any_row = get(store.clone(), ROOT).await;
    caught_up(&store).await;
    execute(
        &store,
        "UPDATE checkpoint SET last_block = start_block - 1, last_block_ts = NULL, \
             target_block = NULL \
         WHERE worker = 'baskets'",
    )
    .await;
    let before_a_commit_of_baskets = get(store, ROOT).await;

    assert_eq!(
        as_of(&before_any_row.body),
        json!({"block": null, "time": null, "sources": {"validators": null, "baskets": null}})
    );
    assert_eq!(
        as_of(&before_a_commit_of_baskets.body),
        json!({"block": 9_491_300, "time": "2026-11-12T16:01:12Z", "sources": {
            "validators": {"block": 9_491_300, "time": "2026-11-12T16:01:12Z"},
            "baskets": null}})
    );
}

/// `bt-indexer checkpoint set` leaves the row without the time of its block until the job
/// commits again.
#[tokio::test]
async fn as_of_has_a_block_and_no_time_while_the_time_of_the_block_is_not_stored() {
    let (store, _) = db::migrated().await;
    caught_up(&store).await;
    execute(
        &store,
        "UPDATE checkpoint SET last_block_ts = NULL WHERE worker = 'validators'",
    )
    .await;

    let answer = get(store, "/v1/validators").await;

    assert_eq!(
        as_of(&answer.body),
        json!({"block": 9_491_300, "time": null, "sources": {
            "validators": {"block": 9_491_300, "time": null}}})
    );
}

#[tokio::test]
async fn as_of_follows_a_commit_of_a_job_the_answer_reads() {
    let (store, _) = db::migrated().await;
    caught_up(&store).await;
    let before = get(store.clone(), "/v1/validators").await;

    execute(
        &store,
        "UPDATE checkpoint SET last_block = 9491400, last_block_ts = '2026-11-12T16:21:12Z', \
             updated_at = now() \
         WHERE worker = 'validators'",
    )
    .await;
    let after = get(store, "/v1/validators").await;

    assert_eq!(as_of(&before.body).get("block"), Some(&json!(9_491_300)));
    assert_eq!(
        as_of(&after.body),
        json!({"block": 9_491_400, "time": "2026-11-12T16:21:12Z", "sources": {
            "validators": {"block": 9_491_400, "time": "2026-11-12T16:21:12Z"}}})
    );
}

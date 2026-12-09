#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]
//! What the test binaries of the API share: a database of its own for each test, a response
//! read to its end, and the stores and rows that more than one of them needs.

#[path = "../../../store/tests/support/mod.rs"]
pub mod db;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use bt_api::{ApiConfig, AppState};
use bt_domain::BlockNumber;
use bt_store::{PoolSettings, Store};
use sqlx::Row as _;
use std::net::TcpListener;
use std::time::Duration;
use tower::ServiceExt;

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    pub async fn of(response: Response) -> Answer {
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();

        Answer {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8(body.to_vec()).unwrap(),
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }
}

pub async fn get(app: Router, path: &str) -> Answer {
    let request = Request::get(path).body(Body::empty()).unwrap();

    Answer::of(app.oneshot(request).await.unwrap()).await
}

/// The state of a server whose compat routes and ops routes read through the one pool of
/// `store`.
pub fn state(store: Store, config: ApiConfig, basket_floor: Option<BlockNumber>) -> AppState {
    AppState::new(store.clone(), store, config, basket_floor)
}

/// A store whose database refuses every connection. It connects on first use, and a query fails
/// after 200 ms.
pub fn no_database() -> Store {
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let settings = PoolSettings {
        acquire_timeout: Duration::from_millis(200),
        ..PoolSettings::api(1)
    };

    Store::connect_lazy(&format!("postgres://bt:secret@{closed}/bt"), settings).unwrap()
}

/// Writes the head 9,491,345 and a live row for each compat job that covers its window and has
/// committed the newest block its schedule selects.
pub async fn caught_up(store: &Store) {
    let mut tx = store.begin().await.unwrap();
    for statement in [
        "INSERT INTO chain_head (id, finalized_block, finalized_ts) VALUES (1, 9491345, now())",
        "INSERT INTO checkpoint \
             (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
         VALUES ('prices', 'live', 9260462, 9491345, now(), 9491345, 1), \
                ('validators', 'live', 9491000, 9491300, now(), 9491345, 1), \
                ('epochs', 'live', 9260462, 9491345, now(), 9491345, 1), \
                ('baskets', 'live', 9260500, 9491000, now(), 9491345, 1), \
                ('identities', 'live', 9491000, 9491300, now(), 9491345, 1)",
    ] {
        sqlx::query(statement).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// The settings of a pool that `prepared_plan` can read.
pub fn one_connection() -> PoolSettings {
    PoolSettings {
        max_connections: 1,
        ..PoolSettings::ingest()
    }
}

/// Runs again the one statement the store prepared whose text is `LIKE like`, with `arguments`
/// after its name, and returns its plan with what each node did. The pool must have one
/// connection, so that the statement is on this one.
pub async fn prepared_plan(store: &Store, like: &str, arguments: &str) -> String {
    let mut tx = store.begin().await.unwrap();
    let prepared: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pg_prepared_statements WHERE statement LIKE $1")
            .bind(like)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    assert_eq!(prepared.len(), 1, "{prepared:?}");
    let explain = format!(
        "EXPLAIN (ANALYZE) EXECUTE {}{arguments}",
        prepared.first().unwrap()
    );
    let lines = sqlx::raw_sql(&explain).fetch_all(&mut *tx).await.unwrap();
    let plan: Vec<String> = lines.iter().map(|line| line.get(0)).collect();

    plan.join("\n")
}

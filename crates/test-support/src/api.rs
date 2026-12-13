#![allow(clippy::indexing_slicing)]
//! What the test binaries of the API share: a database of its own for each test, a response
//! read to its end, and the stores and rows that more than one of them needs.

pub use crate::db;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use bt_api::{ApiConfig, AppState};
use bt_store::{PoolSettings, Store, StoreError};
use sqlx::{PgTransaction, Row as _};
use std::fmt::{self, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tower::ServiceExt;
use tracing::field::{Field, Visit};
use tracing::span;

/// A response, read to its end.
pub struct Answer {
    /// The status.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The body as text. A byte that is not UTF-8, as gzip has, reads as U+FFFD.
    pub body: String,
    /// The body as it was sent.
    pub bytes: Vec<u8>,
}

impl Answer {
    /// Reads `response` to its end.
    pub async fn of(response: Response) -> Answer {
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();

        Answer {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8_lossy(&body).into_owned(),
            bytes: body.to_vec(),
        }
    }

    /// The value of the header `name`, which must be text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }
}

/// The log events of the thread it is the default subscriber of, each as its level and then its
/// `name=value` fields, with a space after each. An event's text is its `message` field.
#[derive(Clone, Default)]
pub struct Events(Arc<Mutex<Vec<String>>>);

impl Events {
    /// Records the events of this thread until the guard is dropped.
    pub fn record() -> (Events, tracing::subscriber::DefaultGuard) {
        let events = Events::default();
        let guard = tracing::subscriber::set_default(events.clone());
        (events, guard)
    }

    /// The events recorded so far whose fields contain `text`.
    pub fn with(&self, text: &str) -> Vec<String> {
        let events = self.0.lock().unwrap();
        events
            .iter()
            .filter(|event| event.contains(text))
            .cloned()
            .collect()
    }
}

impl tracing::Subscriber for Events {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(format!("{} ", event.metadata().level()));
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        write!(self.0, "{}={value:?} ", field.name()).unwrap();
    }
}

/// The JSON log lines this thread writes at `info` and above, as the production subscriber
/// writes them, while the guard lives.
#[derive(Clone, Default)]
pub struct JsonLines(Arc<Mutex<Vec<u8>>>);

impl JsonLines {
    /// Starts recording, with the guards that keep the recording on this thread.
    pub fn record() -> (
        JsonLines,
        (tracing::subscriber::DefaultGuard, tracing::Dispatch),
    ) {
        let lines = JsonLines::default();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_writer(lines.clone())
            .finish();
        // With a second dispatcher alive, tracing asks each one whether a callsite is on,
        // instead of the one that reached the callsite first, which can be another test's.
        let second = tracing::Dispatch::new(tracing_subscriber::registry());
        let default = tracing::subscriber::set_default(subscriber);
        (lines, (default, second))
    }

    /// Each line's `level`, `message`, and the fields of the span it was written in.
    pub fn written(&self) -> Vec<serde_json::Value> {
        let bytes = self.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                serde_json::json!({
                    "level": line["level"],
                    "message": line["message"],
                    "span": line["span"],
                })
            })
            .collect()
    }
}

impl std::io::Write for JsonLines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for JsonLines {
    type Writer = JsonLines;

    fn make_writer(&'a self) -> JsonLines {
        self.clone()
    }
}

/// The rows in the `data` of a list body.
pub fn data(body: &str) -> Vec<serde_json::Value> {
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    body.get("data").unwrap().as_array().unwrap().clone()
}

/// Follows `next_cursor` from `path` to the last page, and returns the rows of each page.
pub async fn pages(app: Router, path: &str) -> Vec<Vec<serde_json::Value>> {
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let path = match &cursor {
            Some(cursor) if path.contains('?') => format!("{path}&cursor={cursor}"),
            Some(cursor) => format!("{path}?cursor={cursor}"),
            None => path.to_owned(),
        };
        let answer = get(app.clone(), &path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        let body: serde_json::Value = serde_json::from_str(&answer.body).unwrap();
        pages.push(data(&answer.body));
        match body.get("next_cursor").and_then(|next| next.as_str()) {
            Some(next) => cursor = Some(next.to_owned()),
            None => return pages,
        }
    }
}

/// Sends `GET path` through `app`, with no port.
pub async fn get(app: Router, path: &str) -> Answer {
    get_with(app, path, &[]).await
}

/// `get`, with each of `headers` as `(name, value)` on the request.
pub async fn get_with(app: Router, path: &str, headers: &[(&str, &str)]) -> Answer {
    let mut request = Request::get(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::empty()).unwrap();

    Answer::of(app.oneshot(request).await.unwrap()).await
}

/// The state of a server whose data routes and ops routes read through the one pool of
/// `store`.
pub fn state(store: Store, config: ApiConfig) -> AppState {
    AppState::new(store.clone(), store, config)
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

/// A transaction that holds one connection of `store` until it is dropped.
///
/// A pool gives up opening a connection at its acquire timeout, which a loaded machine can pass
/// on a pool whose timeout is short on purpose. This asks again for up to 30 s, so that only
/// the request a test sends later meets the short timeout.
pub async fn hold(store: &Store) -> PgTransaction<'static> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match store.begin().await {
            Err(StoreError::Db(sqlx::Error::PoolTimedOut)) if Instant::now() < deadline => {}
            held => return held.unwrap(),
        }
    }
}

/// Opens `count` connections of `store` and leaves them idle in its pool, so that a request
/// takes one without connecting.
pub async fn open_connections(store: &Store, count: usize) {
    let mut held = Vec::with_capacity(count);
    for _ in 0..count {
        held.push(hold(store).await);
    }
}

/// Writes the head 9,491,345 and a live row for each job that has committed the newest block
/// its schedule selects.
///
/// Each job started at the head 3,691 blocks earlier, at 12 s a block, so `prices` and
/// `epochs` hold 44,292 s of history, `validators` and `identities` 44,400 s, and `baskets`
/// 42,000 s.
pub async fn caught_up(store: &Store) {
    let mut tx = store.begin().await.unwrap();
    for statement in [
        "INSERT INTO chain_head (id, finalized_block, finalized_ts) \
         VALUES (1, 9491345, '2026-11-12T16:10:12Z')",
        "INSERT INTO checkpoint \
             (worker, start_setting, start_block, start_block_ts, last_block, \
              last_block_ts, target_block, blocks_per_sec) \
         VALUES ('prices', 'head', 9487654, '2026-11-12T03:52:00Z', 9491345, \
                 '2026-11-12T16:10:12Z', 9491345, 1), \
                ('validators', 'head', 9487600, '2026-11-12T03:41:12Z', 9491300, \
                 '2026-11-12T16:01:12Z', 9491345, 1), \
                ('epochs', 'head', 9487654, '2026-11-12T03:52:00Z', 9491345, \
                 '2026-11-12T16:10:12Z', 9491345, 1), \
                ('baskets', 'head', 9487500, '2026-11-12T03:21:12Z', 9491000, \
                 '2026-11-12T15:01:12Z', 9491345, 1), \
                ('identities', 'head', 9487600, '2026-11-12T03:41:12Z', 9491300, \
                 '2026-11-12T16:01:12Z', 9491345, 1)",
    ] {
        sqlx::query(statement).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// Writes a pool for each of `netuids` at the head block that `caught_up` writes, so that
/// `GET /v1/subnets/{netuid}` serves each of them.
pub async fn pools(store: &Store, netuids: &[i32]) {
    let mut tx = store.begin().await.unwrap();
    for netuid in netuids {
        sqlx::query(
            "INSERT INTO subnet_price \
                 (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, \
                  lifetime_volume) \
             VALUES ('2026-11-12T16:10:12Z', 9491345, $1, 1000000000, 1, 1, 1, 0)",
        )
        .bind(netuid)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

/// Writes a validator with no stake and no rank, whose hotkey is 32 bytes of `byte`, so that
/// `GET /v1/validators/{hotkey}` serves it.
pub async fn unranked_validator(store: &Store, byte: u8) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO validator \
             (hotkey, take, weighted_stake, nominators, active_subnets, \
              updated_block) \
         VALUES ($1, 0, 0, 0, 0, 9491300)",
    )
    .bind(vec![byte; 32])
    .execute(&mut *tx)
    .await
    .unwrap();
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

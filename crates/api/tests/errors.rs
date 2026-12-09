#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every failure through the router: its status, its problem body, its headers, and what it
//! writes to the log.

#[path = "../../store/tests/support/mod.rs"]
mod db;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::routing::get;
use bt_api::{ApiConfig, ApiError, AppState, router, router_with};
use bt_store::{PoolSettings, Store, StoreError};
use std::fmt::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;
use tracing::field::{Field, Visit};
use tracing::span;

const HOUR: Duration = Duration::from_secs(3600);

/// The product router, with routes that fail on purpose in the place of the compat routes.
struct Failing {
    router: Router,
    /// The `/test/slow` requests that reached the handler, each of which holds a slot.
    slow: Arc<AtomicUsize>,
}

impl Failing {
    fn new(store: Store, max_concurrent_requests: usize) -> Failing {
        let slow = Arc::new(AtomicUsize::new(0));
        let entered = Arc::clone(&slow);
        let db = store.clone();
        let compat = Router::new()
            .route(
                "/test/slow",
                get(move || async move {
                    entered.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(HOUR).await;
                }),
            )
            .route("/test/panic", get(panics))
            .route("/test/db", get(move || cut_by_statement_timeout(db)));
        let config = ApiConfig {
            max_concurrent_requests,
            ..ApiConfig::default()
        };

        Failing {
            router: router_with(compat, AppState::new(store.clone(), store, config, None)),
            slow,
        }
    }

    async fn send(&self, method: Method, path: &str) -> Answer {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("x-request-id", "from-the-client")
            .body(Body::empty())
            .unwrap();

        Answer::of(self.router.clone().oneshot(request).await.unwrap()).await
    }

    async fn get(&self, path: &str) -> Answer {
        self.send(Method::GET, path).await
    }

    /// Starts `slots` requests that never answer, and returns once each one holds a slot.
    async fn hold(&self, slots: usize) {
        for _ in 0..slots {
            let request = Request::get("/test/slow").body(Body::empty()).unwrap();
            tokio::spawn(self.router.clone().oneshot(request));
        }
        while self.slow.load(Ordering::Relaxed) < slots {
            tokio::task::yield_now().await;
        }
    }
}

#[expect(clippy::panic, reason = "`/test/panic` asks for this panic")]
async fn panics() {
    panic!("the test handler panics")
}

async fn cut_by_statement_timeout(store: Store) -> Result<(), ApiError> {
    let mut tx = store.begin().await?;
    for statement in ["SET LOCAL statement_timeout = '10ms'", "SELECT pg_sleep(1)"] {
        sqlx::query(statement)
            .execute(&mut *tx)
            .await
            .map_err(StoreError::from)?;
    }

    Ok(())
}

/// Writes a head and a row for each compat job that covers its window and is caught up.
async fn ready(store: &Store) {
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

/// A store that no test may query. It connects on first use, and nothing listens at its address.
fn no_database() -> Store {
    Store::connect_lazy("postgres://bt:secret@127.0.0.1:1/bt", PoolSettings::api(1)).unwrap()
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Answer {
    async fn of(response: axum::response::Response) -> Answer {
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();

        Answer {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8(body.to_vec()).unwrap(),
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }

    /// Asserts the status and the body, and the headers that every failure carries.
    fn assert_problem(&self, status: StatusCode, body: &str) {
        assert_eq!(self.status, status);
        assert_eq!(self.body, body);
        assert_eq!(
            self.header("content-type"),
            Some("application/problem+json")
        );
        assert_eq!(self.header("access-control-allow-origin"), Some("*"));
        assert_eq!(self.header("x-request-id"), Some("from-the-client"));
    }
}

/// The log events of the thread it is the default subscriber of, each as its level and then its
/// `name=value` fields, with a space after each. An event's text is its `message` field.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<String>>>);

impl Events {
    /// Records the events of this thread until the guard is dropped.
    fn record() -> (Events, tracing::subscriber::DefaultGuard) {
        let events = Events::default();
        let guard = tracing::subscriber::set_default(events.clone());
        (events, guard)
    }

    /// The events recorded so far whose fields contain `text`.
    fn with(&self, text: &str) -> Vec<String> {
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

#[tokio::test]
async fn an_unknown_path_answers_404() {
    let app = Failing::new(no_database(), 64);

    let answer = app.get("/nope").await;

    answer.assert_problem(
        StatusCode::NOT_FOUND,
        r#"{"detail":"route not found","status":404,"title":"Not Found","type":"about:blank"}"#,
    );
}

#[tokio::test]
async fn a_netuid_that_is_not_a_u16_answers_400_before_any_query() {
    let store = no_database();
    let app = router(AppState::new(
        store.clone(),
        store,
        ApiConfig::default(),
        None,
    ));

    for (netuid, detail) in [
        ("70000", "Invalid URL: Cannot parse `70000` to a `u16`"),
        ("65536", "Invalid URL: Cannot parse `65536` to a `u16`"),
        ("-1", "Invalid URL: Cannot parse `-1` to a `u16`"),
        ("1.5", "Invalid URL: Cannot parse `1.5` to a `u16`"),
        ("root", "Invalid URL: Cannot parse `root` to a `u16`"),
    ] {
        let request = Request::get(format!("/subnets/{netuid}/validators"))
            .header("x-request-id", "from-the-client")
            .body(Body::empty())
            .unwrap();

        let answer = Answer::of(app.clone().oneshot(request).await.unwrap()).await;

        answer.assert_problem(
            StatusCode::BAD_REQUEST,
            &format!(
                r#"{{"detail":"{detail}","status":400,"title":"Bad Request","type":"about:blank"}}"#
            ),
        );
        assert_eq!(answer.header("cache-control"), None, "{netuid}");
    }
}

#[tokio::test]
async fn a_method_the_route_lacks_answers_405_and_names_the_ones_it_has() {
    let app = Failing::new(no_database(), 64);

    for path in ["/healthz", "/test/slow"] {
        let answer = app.send(Method::POST, path).await;

        answer.assert_problem(
            StatusCode::METHOD_NOT_ALLOWED,
            r#"{"detail":"method not allowed","status":405,"title":"Method Not Allowed","type":"about:blank"}"#,
        );
        assert_eq!(answer.header("allow"), Some("GET,HEAD"), "{path}");
    }
}

#[tokio::test]
async fn a_panic_answers_500_frees_its_slot_and_only_the_log_holds_its_message() {
    let (events, _guard) = Events::record();
    let one_at_a_time = 1;
    let app = Failing::new(no_database(), one_at_a_time);

    for _ in 0..2 {
        let answer = app.get("/test/panic").await;

        answer.assert_problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"detail":"internal error","status":500,"title":"Internal Server Error","type":"about:blank"}"#,
        );
    }
    let logged = events.with("a request failed: internal error");
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert!(logged[0].starts_with("ERROR "), "{logged:?}");
    assert!(
        logged[0].contains("handler panicked: the test handler panics"),
        "{logged:?}"
    );
}

#[tokio::test]
async fn a_request_over_the_limit_answers_503_on_every_compat_route() {
    let app = Failing::new(no_database(), 2);
    app.hold(2).await;

    for path in ["/test/slow", "/test/panic"] {
        let answer = app.get(path).await;

        answer.assert_problem(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"detail":"server overloaded","status":503,"title":"Service Unavailable","type":"about:blank"}"#,
        );
        assert_eq!(answer.header("retry-after"), Some("1"), "{path}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_runs_10_seconds_answers_504() {
    let app = Failing::new(no_database(), 64);
    let started = tokio::time::Instant::now();

    let answer = app.get("/test/slow").await;

    answer.assert_problem(
        StatusCode::GATEWAY_TIMEOUT,
        r#"{"detail":"request timed out","status":504,"title":"Gateway Timeout","type":"about:blank"}"#,
    );
    assert_eq!(started.elapsed().as_secs(), 10);
}

#[tokio::test]
async fn a_query_cut_by_statement_timeout_answers_503_and_only_the_log_holds_its_cause() {
    let (store, _) = db::migrated().await;
    let app = Failing::new(store, 64);
    let (events, _guard) = Events::record();

    let answer = app.get("/test/db").await;

    answer.assert_problem(
        StatusCode::SERVICE_UNAVAILABLE,
        r#"{"detail":"database unavailable","status":503,"title":"Service Unavailable","type":"about:blank"}"#,
    );
    assert_eq!(answer.header("retry-after"), Some("1"));
    let logged = events.with("a request failed: database unavailable");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].starts_with("ERROR "), "{logged:?}");
    for cause in [
        r#"code: "57014""#,
        "canceling statement due to statement timeout",
    ] {
        assert!(logged[0].contains(cause), "{logged:?}");
    }
}

#[tokio::test]
async fn the_ops_routes_and_the_fallback_answer_while_the_limit_is_held() {
    let (store, _) = db::migrated().await;
    ready(&store).await;
    let app = Failing::new(store, 2);
    app.hold(2).await;

    let shed = app.get("/test/slow").await;
    let health = app.get("/healthz").await;
    let readyz = app.get("/readyz").await;
    let status = app.get("/status").await;
    let docs = app.get("/docs/").await;
    let openapi = app.get("/openapi.json").await;
    let unknown = app.get("/nope").await;

    assert_eq!(shed.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(readyz.status, StatusCode::OK);
    assert_eq!(status.status, StatusCode::OK);
    assert!(
        status.body.contains(r#""ready":true,"not_ready":[]"#),
        "{}",
        status.body
    );
    assert_eq!(docs.status, StatusCode::OK);
    assert_eq!(openapi.status, StatusCode::OK);
    assert!(
        openapi.body.starts_with(r#"{"openapi":"3.1.0""#),
        "{}",
        openapi.body
    );
    assert!(!openapi.body.contains("/test/"), "{}", openapi.body);
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_request_without_an_id_gets_a_uuid() {
    let app = Failing::new(no_database(), 64);
    let request = Request::get("/nope").body(Body::empty()).unwrap();

    let answer = Answer::of(app.router.clone().oneshot(request).await.unwrap()).await;

    let id = answer.header("x-request-id").unwrap();
    let groups: Vec<usize> = id.split('-').map(str::len).collect();
    assert_eq!(groups, [8, 4, 4, 4, 12], "{id}");
    assert!(
        id.chars().all(|c| c == '-' || c.is_ascii_hexdigit()),
        "{id}"
    );
}

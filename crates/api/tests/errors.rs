#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every failure through the router: its status, its problem body, its headers, and what it
//! writes to the log.

use bt_test_support::api as support;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::routing::get;
use bt_api::{ApiConfig, ApiError, router, router_with};
use bt_store::{Store, StoreError};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use support::{Answer, Events, JsonLines, caught_up, db, no_database};
use tower::ServiceExt;

const HOUR: Duration = Duration::from_secs(3600);

/// The product router, with routes that fail on purpose in the place of the data routes.
struct Failing {
    router: Router,
    /// The `/test/slow` requests that reached the handler, each of which holds a slot.
    slow: Arc<AtomicUsize>,
}

impl Failing {
    fn new(store: Store, max_concurrent_requests: usize) -> Failing {
        let config = ApiConfig {
            max_concurrent_requests,
            ..ApiConfig::default()
        };
        Failing::with(store, config)
    }

    fn with(store: Store, config: ApiConfig) -> Failing {
        let slow = Arc::new(AtomicUsize::new(0));
        let entered = Arc::clone(&slow);
        let db = store.clone();
        let sleeper = store.clone();
        let data = Router::new()
            .route(
                "/test/slow",
                get(move || async move {
                    entered.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(HOUR).await;
                }),
            )
            .route("/test/panic", get(panics))
            .route(
                "/test/db",
                get(move || cut_by_statement_timeout(db.clone())),
            )
            .route("/test/sleep", get(move || sleeps(sleeper.clone())));

        Failing {
            router: router_with(data, support::state(store, config)),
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

/// One statement of a second, under the `statement_timeout` of the pool.
async fn sleeps(store: Store) -> Result<(), ApiError> {
    let mut tx = store.begin().await?;
    sqlx::query("SELECT pg_sleep(1)")
        .execute(&mut *tx)
        .await
        .map_err(StoreError::from)?;

    Ok(())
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

/// The body of a 400 for the parameter `name`.
fn invalid_parameter(name: &str, detail: &str) -> String {
    format!(
        r#"{{"detail":"{detail}","invalid_params":[{{"name":"{name}","reason":"{detail}"}}],"status":400,"title":"Bad Request","type":"/problems/invalid-parameter"}}"#
    )
}

/// Asserts the status and the body of `answer`, and the headers that every failure carries.
fn assert_problem(answer: &Answer, status: StatusCode, body: &str) {
    assert_eq!(answer.status, status);
    assert_eq!(answer.body, body);
    assert_eq!(
        answer.header("content-type"),
        Some("application/problem+json")
    );
    assert_eq!(answer.header("access-control-allow-origin"), Some("*"));
    assert_eq!(answer.header("x-request-id"), Some("from-the-client"));
}

#[tokio::test]
async fn an_unknown_path_answers_404() {
    let app = Failing::new(no_database(), 64);

    let answer = app.get("/nope").await;

    assert_problem(
        &answer,
        StatusCode::NOT_FOUND,
        r#"{"detail":"route not found","status":404,"title":"Not Found","type":"/problems/not-found"}"#,
    );
}

/// The first design served these five paths. None has an alias or a redirect.
#[tokio::test]
async fn the_paths_of_the_first_design_answer_404() {
    let app = router(support::state(no_database(), ApiConfig::default()));

    for path in [
        "/pools",
        "/validators",
        "/subnets/1/validators",
        "/validators/5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY/subnets",
        "/v1/subnet-identities",
    ] {
        let answer = support::get(app.clone(), path).await;

        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            answer.body,
            r#"{"detail":"route not found","status":404,"title":"Not Found","type":"/problems/not-found"}"#,
            "{path}"
        );
        assert_eq!(answer.header("location"), None, "{path}");
    }
}

#[tokio::test]
async fn a_netuid_that_is_not_a_whole_number_to_65535_answers_400_before_any_query() {
    let app = router(support::state(no_database(), ApiConfig::default()));

    for netuid in ["70000", "65536", "-1", "+7", "1.5", "0x7", "7%20", "root"] {
        for path in [
            format!("/v1/subnets/{netuid}"),
            format!("/v1/subnets/{netuid}/stakes"),
        ] {
            let request = Request::get(&path)
                .header("x-request-id", "from-the-client")
                .body(Body::empty())
                .unwrap();

            let answer = Answer::of(app.clone().oneshot(request).await.unwrap()).await;

            assert_problem(
                &answer,
                StatusCode::BAD_REQUEST,
                &invalid_parameter("netuid", "the netuid is not a whole number from 0 to 65535"),
            );
            assert_eq!(answer.header("cache-control"), None, "{path}");
        }
    }
}

/// A parameter that the route does not take, or one given twice, is not ignored, so a typo of a
/// filter does not answer the list without the filter.
#[tokio::test]
async fn a_query_parameter_the_route_does_not_take_answers_400_before_any_query() {
    let app = router(support::state(no_database(), ApiConfig::default()));
    let alice = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";
    let takes_none = |name: &str| {
        let detail = format!("{name} is not a query parameter of this route, which takes none");
        invalid_parameter(name, &detail)
    };
    let takes_a_page = |name: &str| {
        let detail =
            format!("{name} is not a query parameter of this route, which takes limit, cursor");
        invalid_parameter(name, &detail)
    };
    let twice = |name: &str| {
        let detail = format!("the query parameter {name} is given more than once");
        invalid_parameter(name, &detail)
    };

    for (path, body) in [
        (
            "/v1/subnets?min_stake=1".to_owned(),
            takes_a_page("min_stake"),
        ),
        (
            "/v1/subnets?limit=5&Limit=5".to_owned(),
            takes_a_page("Limit"),
        ),
        ("/v1/subnets/1?limit=5".to_owned(), takes_none("limit")),
        (
            "/v1/subnets/1/stakes?min_stake_rao=1".to_owned(),
            takes_a_page("min_stake_rao"),
        ),
        (
            "/v1/validators?min_stake=1".to_owned(),
            invalid_parameter(
                "min_stake",
                "min_stake is not a query parameter of this route, which takes limit, cursor, \
                 min_stake_rao",
            ),
        ),
        (
            format!("/v1/validators/{alice}?cursor=01"),
            takes_none("cursor"),
        ),
        (
            format!("/v1/validators/{alice}/stakes?limit=1"),
            takes_none("limit"),
        ),
        (format!("/v1/validators/{alice}/stakes?x"), takes_none("x")),
        ("/v1/subnets?limit=1&limit=2".to_owned(), twice("limit")),
        (
            "/v1/validators?min_stake_rao=1&min_stake_rao=1".to_owned(),
            twice("min_stake_rao"),
        ),
    ] {
        let answer = support::get(app.clone(), &path).await;

        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(answer.body, body, "{path}");
    }
}

#[tokio::test]
async fn a_method_the_route_lacks_answers_405_and_names_the_ones_it_has() {
    let app = Failing::new(no_database(), 64);

    for path in ["/healthz", "/test/slow"] {
        let answer = app.send(Method::POST, path).await;

        assert_problem(
            &answer,
            StatusCode::METHOD_NOT_ALLOWED,
            r#"{"detail":"method not allowed","status":405,"title":"Method Not Allowed","type":"/problems/method-not-allowed"}"#,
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

        assert_problem(
            &answer,
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"detail":"internal error","status":500,"title":"Internal Server Error","type":"/problems/internal"}"#,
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

/// The span fields of a request that `Failing` sends to `route`.
fn request_span(route: &str) -> serde_json::Value {
    json!({"name": "request", "method": "GET", "route": route, "request_id": "from-the-client"})
}

#[tokio::test]
async fn a_failed_request_writes_one_line_in_its_span_and_only_a_500_is_an_error() {
    let full = Failing::new(no_database(), 1);
    full.hold(1).await;
    let app = Failing::new(no_database(), 64);
    let (lines, _recording) = JsonLines::record();

    full.get("/test/slow").await;
    app.get("/nope").await;
    app.get("/healthz").await;
    app.get("/test/panic").await;

    assert_eq!(
        lines.written(),
        [
            json!({
                "level": "WARN",
                "message": "a request failed: server overloaded",
                "span": request_span("/test/slow"),
            }),
            json!({
                "level": "ERROR",
                "message": "a request failed: internal error",
                "span": request_span("/test/panic"),
            }),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_request_that_times_out_writes_one_warning() {
    let app = Failing::new(no_database(), 64);
    let (lines, _recording) = JsonLines::record();

    app.get("/test/slow").await;

    assert_eq!(
        lines.written(),
        [json!({
            "level": "WARN",
            "message": "a request failed: request timed out",
            "span": request_span("/test/slow"),
        })]
    );
}

#[tokio::test]
async fn a_request_over_the_limit_answers_503_on_every_data_route() {
    let app = Failing::new(no_database(), 2);
    app.hold(2).await;

    for path in ["/test/slow", "/test/panic"] {
        let answer = app.get(path).await;

        assert_problem(
            &answer,
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"detail":"server overloaded","status":503,"title":"Service Unavailable","type":"/problems/overloaded"}"#,
        );
        assert_eq!(answer.header("retry-after"), Some("1"), "{path}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_runs_10_seconds_answers_504() {
    let app = Failing::new(no_database(), 64);
    let started = tokio::time::Instant::now();

    let answer = app.get("/test/slow").await;

    assert_problem(
        &answer,
        StatusCode::GATEWAY_TIMEOUT,
        r#"{"detail":"request timed out","status":504,"title":"Gateway Timeout","type":"/problems/timeout"}"#,
    );
    assert_eq!(started.elapsed().as_secs(), 10);
}

#[tokio::test(start_paused = true)]
async fn a_request_answers_504_after_the_request_timeout_it_is_given() {
    let config = ApiConfig {
        request_timeout: Duration::from_secs(3),
        ..ApiConfig::default()
    };
    let app = Failing::with(no_database(), config);
    let started = tokio::time::Instant::now();

    let answer = app.get("/test/slow").await;

    assert_eq!(answer.status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(started.elapsed().as_secs(), 3);
}

/// `api.statement_timeout` reaches the pool through `ApiConfig::pool`.
#[tokio::test]
async fn a_statement_runs_no_longer_than_the_statement_timeout_it_is_given() {
    let (_, url) = db::migrated().await;
    let config = ApiConfig {
        statement_timeout: Duration::from_millis(100),
        ..ApiConfig::default()
    };
    let store = Store::connect(&url, config.pool(1)).await.unwrap();
    let app = Failing::with(store, config);
    let started = std::time::Instant::now();

    let answer = app.get("/test/sleep").await;

    assert_eq!(
        answer.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        answer.body
    );
    assert!(
        answer.body.contains("/problems/unavailable"),
        "{}",
        answer.body
    );
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_query_cut_by_statement_timeout_answers_503_and_only_the_log_holds_its_cause() {
    let (store, _) = db::migrated().await;
    let app = Failing::new(store, 64);
    let (events, _guard) = Events::record();

    let answer = app.get("/test/db").await;

    assert_problem(
        &answer,
        StatusCode::SERVICE_UNAVAILABLE,
        r#"{"detail":"database unavailable","status":503,"title":"Service Unavailable","type":"/problems/unavailable"}"#,
    );
    assert_eq!(answer.header("retry-after"), Some("1"));
    let logged = events.with("a request failed: database unavailable");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].starts_with("WARN "), "{logged:?}");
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
    caught_up(&store).await;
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

/// A client id goes into every log line of its request, so the server keeps it only when it is
/// at most 64 bytes of letters, digits, `.`, `_` and `-`, and gives a UUID otherwise.
#[tokio::test]
async fn a_client_request_id_is_kept_only_when_it_is_short_and_plain() {
    let app = Failing::new(no_database(), 64);
    let longest = "a".repeat(64);
    let too_long = "a".repeat(65);
    let id_of = async |ids: &[&str]| {
        let mut request = Request::get("/nope");
        for id in ids {
            request = request.header("x-request-id", *id);
        }
        let request = request.body(Body::empty()).unwrap();
        let answer = Answer::of(app.router.clone().oneshot(request).await.unwrap()).await;
        answer.header("x-request-id").unwrap().to_owned()
    };
    let is_uuid = |id: &str| {
        id.split('-').map(str::len).eq([8, 4, 4, 4, 12])
            && id.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
    };

    for kept in ["from-the-client", "Trace_1.2-x", longest.as_str()] {
        assert_eq!(id_of(&[kept]).await, kept);
    }
    for replaced in [
        &[too_long.as_str()][..],
        &["two words"],
        &["a\"quote"],
        &["line\tbreak"],
        &[""],
        &["first", "second"],
    ] {
        let id = id_of(replaced).await;
        assert!(is_uuid(&id), "{replaced:?} gave {id}");
    }
}

/// A browser on any origin may read the API with `GET` and `HEAD`, and a preflight for any
/// other method names only those two.
#[tokio::test]
async fn cors_allows_any_origin_to_get_and_no_other_method() {
    let app = Failing::new(no_database(), 64);

    for method in ["GET", "DELETE", "POST"] {
        let request = Request::builder()
            .method(Method::OPTIONS)
            .uri("/healthz")
            .header("origin", "https://example.com")
            .header("access-control-request-method", method)
            .header("access-control-request-headers", "if-none-match")
            .body(Body::empty())
            .unwrap();

        let answer = Answer::of(app.router.clone().oneshot(request).await.unwrap()).await;

        assert_eq!(
            answer.header("access-control-allow-origin"),
            Some("*"),
            "{method}"
        );
        assert_eq!(
            answer.header("access-control-allow-methods"),
            Some("GET,HEAD"),
            "{method}"
        );
        assert_eq!(
            answer.header("access-control-allow-headers"),
            Some("*"),
            "{method}"
        );
    }
}

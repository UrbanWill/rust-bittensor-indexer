#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The HTTP metrics that the router records for each request.

use bt_test_support::api as support;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request};
use axum::routing::get;
use bt_api::{ApiConfig, router_with};
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use tower::ServiceExt;

fn series<N>(text: &str, n: N) -> (String, N) {
    (text.to_owned(), n)
}

#[tokio::test]
async fn requests_are_recorded_by_route_template_method_and_status() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let data = Router::new().route("/v1/subnets/{netuid}/stakes", get(|| async {}));
    let state = support::state(support::no_database(), ApiConfig::default());
    let app = router_with(data, state);

    for (method, path) in [
        ("GET", "/v1/subnets/1/stakes"),
        ("GET", "/v1/subnets/2/stakes"),
        ("POST", "/healthz"),
        ("GET", "/nope"),
        ("PURGE", "/nope"),
    ] {
        let request = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(path)
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap();
    }

    let mut counted = Vec::new();
    let mut timed = Vec::new();
    for (key, _, _, value) in snapshotter.snapshot().into_vec() {
        let labels: Vec<String> = key
            .key()
            .labels()
            .map(|label| format!("{}={}", label.key(), label.value()))
            .collect();
        let series = format!("{}{{{}}}", key.key().name(), labels.join(","));
        match value {
            DebugValue::Counter(requests) => counted.push((series, requests)),
            DebugValue::Histogram(samples) => timed.push((series, samples.len())),
            DebugValue::Gauge(_) => panic!("{series} is a gauge"),
        }
    }
    counted.sort();
    timed.sort();
    assert_eq!(
        counted,
        [
            series(
                "bt_http_requests_total{route=/healthz,method=POST,status=405}",
                1
            ),
            series(
                "bt_http_requests_total{route=/v1/subnets/{netuid}/stakes,method=GET,status=200}",
                2
            ),
            series(
                "bt_http_requests_total{route=unmatched,method=GET,status=404}",
                1
            ),
            series(
                "bt_http_requests_total{route=unmatched,method=other,status=404}",
                1
            ),
        ]
    );
    assert_eq!(
        timed,
        [
            series("bt_http_request_seconds{route=/healthz,method=POST}", 1),
            series(
                "bt_http_request_seconds{route=/v1/subnets/{netuid}/stakes,method=GET}",
                2
            ),
            series("bt_http_request_seconds{route=unmatched,method=GET}", 1),
            series("bt_http_request_seconds{route=unmatched,method=other}", 1),
        ]
    );
}

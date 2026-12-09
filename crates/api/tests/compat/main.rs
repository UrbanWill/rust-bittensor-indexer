#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The compat routes through the router: the squid's golden tests, ported, and tao-data-api's own
//! schemas run against each body.

#[path = "../../../store/tests/support/mod.rs"]
mod db;
mod identities;
mod pools;
mod stake;
mod validators;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use bt_api::{ApiConfig, AppState, router};
use bt_store::Store;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tower::ServiceExt;

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }
}

async fn get(store: Store, path: &str) -> Answer {
    let app = router(AppState::new(
        store.clone(),
        store,
        ApiConfig::default(),
        None,
    ));
    let request = Request::get(path).body(Body::empty()).unwrap();
    let (parts, body) = app.oneshot(request).await.unwrap().into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();

    Answer {
        status: parts.status,
        headers: parts.headers,
        body: String::from_utf8(body.to_vec()).unwrap(),
    }
}

/// Parses `body` with the schema tao-data-api parses `route`'s response with, through
/// `tests/compat/check.mjs`. Fails when `node` or the harness's `zod` is missing, so that a
/// machine without them cannot pass the test.
fn assert_tda_schema(route: &str, body: &str) {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut node = Command::new("node")
        .arg("tests/compat/check.mjs")
        .arg(route)
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the schema test runs `node`, which must be on the PATH");
    node.stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    let output = node.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "{route} fails tao-data-api's schema ({}). Run `npm ci --prefix tests/compat` if zod is \
         missing.\n{}\nbody: {body}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
}

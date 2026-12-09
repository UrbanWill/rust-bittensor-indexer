#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The compat routes through the router: the squid's golden tests, ported, and tao-data-api's own
//! schemas run against each body.

mod identities;
mod pools;
mod stake;
#[path = "../support/mod.rs"]
mod support;
mod validators;

use bt_api::{ApiConfig, router};
use bt_store::Store;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use support::{Answer, db};

async fn get(store: Store, path: &str) -> Answer {
    let app = router(support::state(store, ApiConfig::default(), None));

    support::get(app, path).await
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

#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The OpenAPI document through Redocly's linter.

use std::path::Path;
use std::process::Command;

/// Lints the document of the handlers, not the committed file, so that this test and
/// `openapi_is_current` fail apart. Fails when `npm` or the harness's `@redocly/cli` is missing,
/// so that a machine without them cannot pass the test.
#[test]
fn redocly_lint_finds_no_error_in_the_document() {
    let doc = Path::new(env!("CARGO_TARGET_TMPDIR")).join("openapi.json");
    std::fs::write(&doc, bt_api::openapi_json().unwrap()).unwrap();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    // `--no` makes `npm exec` fail on a missing package instead of downloading it.
    let output = Command::new("npm")
        .args([
            "--prefix",
            "tests/compat",
            "exec",
            "--no",
            "--",
            "redocly",
            "lint",
        ])
        .arg(&doc)
        .current_dir(workspace)
        .env("REDOCLY_TELEMETRY", "off")
        .env("REDOCLY_SUPPRESS_UPDATE_NOTICE", "true")
        .output()
        .expect("the lint test runs `npm`, which must be on the PATH");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stderr.contains("Your API description is valid"),
        "redocly lint fails the document ({}). Run `npm ci --prefix tests/compat` if \
         @redocly/cli is missing.\n{}{stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
    );
}

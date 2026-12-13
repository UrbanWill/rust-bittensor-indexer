#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! The built binary, run as an operator runs it: its version, its exit codes, and `migrate`,
//! `ingest` and `serve` against a test database. Every listener binds to port 0, so a run takes
//! no port of a live process.

#[path = "../../store/tests/support/mod.rs"]
mod db;

use bt_store::IngestLock;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_bt-indexer");

/// Each listener of `ingest` and `serve` on a port the system picks.
const NO_FIXED_PORT: [(&str, &str); 2] = [
    ("BT_TELEMETRY__METRICS_ADDR", "127.0.0.1:0"),
    ("BT_API__LISTEN_ADDR", "127.0.0.1:0"),
];

fn command(args: &[&str], vars: &[(&str, &str)]) -> Command {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .env_clear()
        .envs(vars.iter().copied())
        .envs(NO_FIXED_PORT);
    command
}

/// Runs the binary with `vars` and no other variable of this process.
fn run(args: &[&str], vars: &[(&str, &str)]) -> Output {
    command(args, vars).output().unwrap()
}

fn code(out: &Output) -> Option<i32> {
    out.status.code()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn version_prints_the_crate_version_and_the_commit() {
    let out = run(&["--version"], &[]);

    assert_eq!(code(&out), Some(0));
    assert_eq!(
        text(&out.stdout),
        format!(
            "bt-indexer {} (commit {})\n",
            env!("CARGO_PKG_VERSION"),
            env!("BT_GIT_COMMIT")
        )
    );
}

#[test]
fn a_misspelt_variable_exits_78_and_names_the_key_it_meant() {
    let vars = [
        ("BT_DATABASE__URL", "postgres://bt@127.0.0.1:1/bt"),
        ("BT_INGEST__CHANEL_CAPACITY", "9"),
    ];

    let out = run(&["migrate"], &vars);

    assert_eq!(code(&out), Some(78), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains(
            "ingest.chanel_capacity, from the variable BT_INGEST__CHANEL_CAPACITY, is not a \
             setting. Did you mean ingest.channel_capacity?"
        ),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_database_that_does_not_answer_exits_69() {
    let out = run(
        &["migrate"],
        &[("BT_DATABASE__URL", "postgres://bt@127.0.0.1:1/bt")],
    );

    assert_eq!(code(&out), Some(69), "{}", text(&out.stderr));
}

fn migrations() -> usize {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../store/migrations");
    fs::read_dir(dir)
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().extension() == Some("sql".as_ref()))
        .count()
}

#[tokio::test]
async fn migrate_applies_every_migration_to_an_empty_database_and_then_none() {
    let url = db::empty().await;
    let vars = [("BT_DATABASE__URL", url.as_str())];

    let first = run(&["migrate"], &vars);
    let second = run(&["migrate"], &vars);

    assert_eq!(code(&first), Some(0), "{}", text(&first.stderr));
    let applied: Vec<String> = text(&first.stdout).lines().map(str::to_owned).collect();
    assert_eq!(applied.len(), migrations(), "{applied:?}");
    assert!(applied[0].starts_with("applied 0001_"), "{applied:?}");
    assert_eq!(code(&second), Some(0));
    assert_eq!(text(&second.stdout), "database is up to date\n");
}

/// The variables of an `ingest` against `url` and a node that never answers within 1 s.
fn ingest_vars(url: &str) -> [(&str, &str); 3] {
    [
        ("BT_DATABASE__URL", url),
        ("BT_CHAIN__URLS", "wss://127.0.0.1:1"),
        ("BT_CHAIN__RPC_TIMEOUT", "1s"),
    ]
}

#[tokio::test]
async fn ingest_exits_75_while_another_ingest_holds_the_lock() {
    let (_store, url) = db::migrated().await;
    let _held = IngestLock::acquire(&url, "test lock").await.unwrap();

    let out = run(&["ingest"], &ingest_vars(&url));

    assert_eq!(code(&out), Some(75), "{}", text(&out.stdout));
    assert!(
        text(&out.stdout).contains("another `bt-indexer ingest` is running"),
        "{}",
        text(&out.stdout)
    );
}

#[tokio::test]
async fn ingest_exits_69_when_the_node_does_not_answer() {
    let (_store, url) = db::migrated().await;

    let out = run(&["ingest"], &ingest_vars(&url));

    assert_eq!(code(&out), Some(69), "{}", text(&out.stdout));
    assert!(
        text(&out.stdout).contains("cannot connect to the node"),
        "{}",
        text(&out.stdout)
    );
}

/// Waits for a line of `child`'s output that contains `text`, and returns every line so far.
fn wait_for_line(lines: &mpsc::Receiver<String>, text: &str) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(line) = lines.recv_timeout(Duration::from_secs(30)) {
        let found = line.contains(text);
        seen.push(line);
        if found {
            return seen;
        }
    }
    panic!("no line with {text:?} in {seen:?}");
}

fn lines_of(child: &mut Child) -> mpsc::Receiver<String> {
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if tx.send(line.unwrap()).is_err() {
                return;
            }
        }
    });
    rx
}

#[tokio::test]
async fn serve_stops_on_sigterm_and_exits_0() {
    let (_store, url) = db::migrated().await;
    db::login_role("bt_cli_reader").await;
    let read_url = db::as_role(&url, "bt_cli_reader");
    let mut serving = command(&["serve"], &[("BT_DATABASE__READ_URL", read_url.as_str())])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = lines_of(&mut serving);
    wait_for_line(&lines, "serving the API");

    let killed = Command::new("kill")
        .args(["-TERM", &serving.id().to_string()])
        .status()
        .unwrap();
    let status = serving.wait().unwrap();

    assert!(killed.success());
    assert_eq!(status.code(), Some(0));
    wait_for_line(&lines, "\"message\":\"stopped\"");
}

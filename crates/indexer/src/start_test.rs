#![allow(clippy::unwrap_used, clippy::result_large_err)]
//! The start of `ingest` against recorded blocks and a test database: the lines it logs.

#[path = "../../ingest/tests/support/mod.rs"]
mod support;

use super::*;
use bt_chain::FixtureSource;
use std::path::Path;
use support::{Events, within};

const CASES: [&str; 3] = [
    "prices_head_9490001",
    "prices_head_9490002",
    "prices_head_9490003",
];

/// The first words of each line the start logs. The tasks that the start spawns log lines of
/// their own, in between.
const START_STEPS: [&str; 6] = [
    "message=ingest starting ",
    "message=took the ingest lock ",
    "message=connected to the database",
    "message=connected to the node ",
    "message=read the finalized head ",
    "message=started a job ",
];

fn ingest_config(database_url: &str) -> config::Ingest {
    let mut loaded = None;
    figment::Jail::expect_with(|jail| {
        jail.set_env("BT_CHAIN__URLS", "wss://node.invalid/s3cr3t");
        jail.set_env("BT_DATABASE__URL", database_url);
        loaded = Some(config::load::<config::Ingest>().map_err(|err| *err)?);
        Ok(())
    });
    loaded.unwrap()
}

fn recorded() -> FixtureSource {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    FixtureSource::load(&fixtures, &CASES).unwrap()
}

#[tokio::test]
async fn a_start_logs_each_step_and_then_each_job_in_order() {
    let (_store, url) = support::test_db_with_url().await;
    let config = ingest_config(&url);
    let (events, _recording) = Events::record();
    let token = CancellationToken::new();

    log_start("ingest", &config);
    let source = recorded();
    let started = start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await;
    let (_lock, supervisor) = started.unwrap();
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    let lines: Vec<String> = events
        .all()
        .into_iter()
        .filter(|event| START_STEPS.iter().any(|step| event.starts_with(step)))
        .collect();
    let (settings, steps) = lines.split_first().unwrap();
    assert!(
        settings.starts_with(
            "message=ingest starting version=\"0.1.0\" command=\"ingest\" settings=Ingest { "
        ),
        "{settings}"
    );
    for secret in ["s3cr3t", "node.invalid", url.as_str()] {
        assert!(!settings.contains(secret), "{settings}");
    }
    assert_eq!(
        steps,
        [
            "message=took the ingest lock ",
            "message=connected to the database, whose schema version matches ",
            "message=connected to the node ",
            "message=read the finalized head block=9490003 spec=490 ",
            "message=started a job worker=\"prices\" interval_blocks=1 \
             history=Window(172800s) start_block=9468403 last_block=9468402 mode=backfill ",
            "message=started a job worker=\"validators\" interval_blocks=100 history=Latest \
             start_block=9490000 last_block=9489999 mode=backfill ",
            "message=started a job worker=\"epochs\" interval_blocks=1 \
             history=Window(2678400s) start_block=9259603 last_block=9259602 mode=backfill ",
            "message=started a job worker=\"baskets\" interval_blocks=500 \
             history=Window(2678400s) start_block=9260000 last_block=9259999 mode=backfill ",
            "message=started a job worker=\"identities\" interval_blocks=100 history=Latest \
             start_block=9490000 last_block=9489999 mode=backfill ",
        ]
    );
}

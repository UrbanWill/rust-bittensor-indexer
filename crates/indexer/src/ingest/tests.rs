use super::*;
use crate::checkpoint;
use crate::lifecycle::log_start;
use crate::testing::{HEAD, ingest_config, recorded};
use bt_chain::FixtureSource;
use bt_domain::JobName;
use bt_test_support::ingest::{self as support, Events, within};
use std::time::Duration;

const START_STEPS: [&str; 6] = [
    "message=ingest starting ",
    "message=took the ingest lock ",
    "message=connected to the database",
    "message=connected to the node ",
    "message=read the finalized head ",
    "message=started a job ",
];

async fn start_with(url: &str, vars: &[(&str, &str)]) -> anyhow::Result<()> {
    let config = ingest_config(url, vars);
    let token = CancellationToken::new();
    let source = recorded();
    let (_lock, supervisor) =
        start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await?;
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    Ok(())
}

fn job_lines(events: &Events) -> Vec<String> {
    let lines = events.all().into_iter();
    lines
        .filter(|event| {
            event.starts_with("message=started a job ")
                || event.starts_with("message=a job is turned off")
        })
        .collect()
}

#[tokio::test]
async fn a_start_logs_each_step_and_then_each_job_in_order() {
    let (_store, url) = support::db::migrated().await;
    let config = ingest_config(&url, &[]);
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
    let first = format!(
        "message=ingest starting version=\"0.1.0\" commit={:?} command=\"ingest\" \
         settings=Ingest {{ ",
        crate::COMMIT
    );
    assert!(settings.starts_with(&first), "{settings}");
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
            "message=started a job worker=\"prices\" interval_blocks=1 start=window:2d \
             start_block=9475603 last_block=9475602 mode=backfill ",
            "message=started a job worker=\"validators\" interval_blocks=100 start=head \
             start_block=9490000 last_block=9489999 mode=live ",
            "message=started a job worker=\"epochs\" interval_blocks=1 start=window:31d \
             start_block=9266803 last_block=9266802 mode=backfill ",
            "message=started a job worker=\"baskets\" interval_blocks=500 start=window:31d \
             start_block=9267000 last_block=9266999 mode=backfill ",
            "message=started a job worker=\"identities\" interval_blocks=100 start=head \
             start_block=9490000 last_block=9489999 mode=live ",
        ]
    );
}

#[tokio::test]
async fn a_first_start_stores_each_job_s_start_setting_with_the_block_it_gave() {
    let (store, url) = support::db::migrated().await;

    start_with(&url, &[("BT_JOBS__PRICES__START", "head")])
        .await
        .unwrap();

    let rows: Vec<(String, String, u32)> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| {
            let start = cp.start.unwrap().to_string();
            (cp.worker, start, cp.start_block.get())
        })
        .collect();
    let row = |worker: &str, start: &str, block| (worker.to_owned(), start.to_owned(), block);
    assert_eq!(
        rows,
        [
            row("baskets", "window:31d", 9_267_000),
            row("epochs", "window:31d", HEAD - 223_200),
            row("identities", "head", 9_490_000),
            row("prices", "head", HEAD),
            row("validators", "head", 9_490_000),
        ]
    );
}

#[tokio::test]
async fn a_changed_start_setting_stops_the_start_and_keeps_the_checkpoint() {
    let (store, url) = support::db::migrated().await;
    start_with(&url, &[]).await.unwrap();
    let created = store.checkpoint("prices").await.unwrap();

    let changed = start_with(&url, &[("BT_JOBS__PRICES__START", "head")]).await;

    assert_eq!(
        format!("{:#}", changed.unwrap_err()),
        "cannot set up prices: jobs.prices.start is `head`, and the checkpoint of prices was \
         created with \
         `window:2d`. A start setting takes effect only when a job first runs. To keep the \
         stored history, set jobs.prices.start back to `window:2d`. To start prices again \
         from `head`, stop ingest and run `bt-indexer checkpoint reset prices --yes`"
    );
    assert_eq!(created.start_block, BlockNumber::new(HEAD - 14_400));
    assert_eq!(store.checkpoint("prices").await.unwrap(), created);
}

#[tokio::test]
async fn a_failed_start_names_the_step_that_failed() {
    let (_store, url) = support::db::migrated().await;
    let config = ingest_config(&url, &[]);
    let token = CancellationToken::new();

    let refused = async |_table| -> anyhow::Result<FixtureSource> {
        anyhow::bail!("the node refused the connection")
    };
    let failed = start_ingest(&config, &token, refused).await;

    let Err(err) = failed else {
        panic!("a start whose node refuses it started")
    };
    assert_eq!(
        format!("{err:#}"),
        "cannot connect to the node: the node refused the connection"
    );
}

#[tokio::test]
async fn the_head_tracker_runs_before_any_job_is_set_up() {
    let (store, url) = support::db::migrated().await;
    let config = ingest_config(&url, &[]);
    let token = CancellationToken::new();
    let mut held = store.begin().await.unwrap();
    sqlx::query("LOCK TABLE checkpoint IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();

    let starting = tokio::spawn({
        let token = token.clone();
        async move {
            let source = recorded();
            start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await
        }
    });
    let head = within(async {
        loop {
            if let Some(head) = store.chain_head().await.unwrap() {
                break head;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let set_up_while_held = starting.is_finished();
    held.rollback().await.unwrap();
    let (_lock, supervisor) = within(starting).await.unwrap().unwrap();
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    assert_eq!(head.number, BlockNumber::new(HEAD));
    assert!(
        !set_up_while_held,
        "a job was set up while its row was locked"
    );
    assert_eq!(store.checkpoints().await.unwrap().len(), 5);
}

#[tokio::test]
async fn no_job_is_set_up_before_the_head_tracker_publishes_a_head() {
    let (store, url) = support::db::migrated().await;
    let config = ingest_config(&url, &[]);
    let token = CancellationToken::new();
    let mut held = store.begin().await.unwrap();
    sqlx::query("LOCK TABLE chain_head IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();

    let starting = tokio::spawn({
        let token = token.clone();
        async move {
            let source = recorded();
            start_ingest(&config, &token, async |_table| anyhow::Ok(source)).await
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let set_up_while_held = starting.is_finished();
    held.rollback().await.unwrap();
    let (_lock, supervisor) = within(starting).await.unwrap().unwrap();
    token.cancel();
    let _ = within(supervisor.run(Duration::from_secs(5))).await;

    assert!(
        !set_up_while_held,
        "the jobs were set up before the tracker published a head"
    );
    assert_eq!(store.checkpoints().await.unwrap().len(), 5);
}

#[tokio::test]
async fn a_start_after_a_reset_takes_the_new_start_setting() {
    let (store, url) = support::db::migrated().await;
    start_with(&url, &[]).await.unwrap();

    checkpoint::reset(&url, "prices", true).await.unwrap();
    start_with(&url, &[("BT_JOBS__PRICES__START", "head")])
        .await
        .unwrap();

    let prices = store.checkpoint("prices").await.unwrap();
    assert_eq!(prices.start, Some(bt_domain::Start::Head));
    assert_eq!(prices.start_block, BlockNumber::new(HEAD));
}

#[tokio::test]
async fn a_disabled_job_does_not_start_and_is_recorded_as_off() {
    let (store, url) = support::db::migrated().await;
    let (events, _recording) = Events::record();
    let off = [
        ("BT_JOBS__EPOCHS__ENABLED", "false"),
        ("BT_JOBS__BASKETS__ENABLED", "false"),
    ];

    start_with(&url, &off).await.unwrap();

    let started: Vec<String> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| cp.worker)
        .collect();
    assert_eq!(started, ["identities", "prices", "validators"]);
    assert_eq!(
        store.disabled_jobs().await.unwrap(),
        [JobName::Baskets, JobName::Epochs]
    );
    let lines: Vec<String> = job_lines(&events)
        .iter()
        .map(|line| line.split(" interval_blocks").next().unwrap().to_owned())
        .collect();
    assert_eq!(
        lines,
        [
            "message=started a job worker=\"prices\"",
            "message=started a job worker=\"validators\"",
            "message=a job is turned off by its `enabled` setting, and does not start \
             worker=\"epochs\" ",
            "message=a job is turned off by its `enabled` setting, and does not start \
             worker=\"baskets\" ",
            "message=started a job worker=\"identities\"",
        ]
    );
}

#[tokio::test]
async fn a_job_turned_on_again_starts_and_is_no_longer_recorded_as_off() {
    let (store, url) = support::db::migrated().await;
    start_with(&url, &[("BT_JOBS__EPOCHS__ENABLED", "false")])
        .await
        .unwrap();
    let off = store.disabled_jobs().await.unwrap();

    start_with(&url, &[]).await.unwrap();

    assert_eq!(off, [JobName::Epochs]);
    assert_eq!(store.disabled_jobs().await.unwrap(), []);
    assert!(store.checkpoint("epochs").await.is_ok());
}

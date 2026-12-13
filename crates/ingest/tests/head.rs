#![allow(clippy::unwrap_used)]
//! The head tracker against a real database and recorded blocks: the head it publishes, the
//! state it reads to keep the spec table current, and the metadata a read stores.

use bt_test_support::ingest as support;

use bt_chain::{
    BlockSource, Chain, Decodes, EVENTS, FixtureSource, Gate, Item, READS, RpcLimits, VersionTable,
    changes, decode_metadata,
};
use bt_domain::{BlockNumber, BlockRef, Head, SpecVersion, StoredRuntime, ToF64};
use bt_ingest::{DEFAULT_SHUTDOWN_TIMEOUT, Stopped, Supervisor, TaskFailed, load_specs};
use bt_store::Store;
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use support::{EditedFixtures, Events, within};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const CASES: [&str; 3] = [
    "prices_head_9490001",
    "prices_head_9490002",
    "prices_head_9490003",
];
const FIRST: BlockNumber = BlockNumber::new(9_490_001);
const UPGRADE: BlockNumber = BlockNumber::new(9_490_002);
const HEAD: BlockNumber = BlockNumber::new(9_490_003);
const POLL: Duration = Duration::from_millis(10);
const HOUR: Duration = Duration::from_secs(3600);

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn row(spec: u32, block: u32) -> (BlockNumber, SpecVersion) {
    (BlockNumber::new(block), SpecVersion::new(spec))
}

fn table(rows: &[(BlockNumber, SpecVersion)]) -> VersionTable {
    VersionTable::from_rows(rows.iter().copied()).unwrap()
}

/// The three recorded blocks on a chain that has run spec 490 since its real upgrade block.
fn recorded() -> FixtureSource {
    FixtureSource::load(&fixtures(), &CASES)
        .unwrap()
        .with_specs(table(&[row(490, 9_478_217)]))
}

/// The three recorded blocks on a chain that runs spec 488 until `UPGRADE`, whose state
/// reports spec 490. Give each test its own `tag`.
fn upgrading(tag: &str) -> (EditedFixtures, FixtureSource) {
    let dir = EditedFixtures::new(&format!("head-{tag}"));
    for (case, executed_by, state) in [(CASES[0], 488, 488), (CASES[1], 488, 490)] {
        dir.edit(case, |recorded| {
            recorded["spec"] = json!({"executed_by": executed_by, "state": state});
        });
    }
    dir.edit(CASES[2], |_| {});
    let chain_specs = table(&[row(488, 9_442_681), row(490, UPGRADE.get())]);
    let source = dir.source(&CASES).with_specs(chain_specs);

    (dir, source)
}

/// A head tracker that polls every 10 ms, with the head it publishes.
struct Tracker {
    chain: Arc<Chain<FixtureSource>>,
    table: Arc<RwLock<VersionTable>>,
    head: watch::Receiver<Option<BlockRef>>,
    token: CancellationToken,
    running: JoinHandle<Result<Stopped, TaskFailed>>,
}

impl Tracker {
    fn start(source: FixtureSource, known: &[(BlockNumber, SpecVersion)], store: &Store) -> Self {
        let chain = Arc::new(support::chain(source));
        let table = Arc::new(RwLock::new(table(known)));
        let token = CancellationToken::new();
        let mut supervisor = Supervisor::new(token.clone());
        let (heads, head) = watch::channel(None);
        supervisor.spawn_head(
            Arc::clone(&chain),
            store.clone(),
            Arc::clone(&table),
            heads,
            POLL,
            HOUR,
        );
        let running = tokio::spawn(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT));

        Tracker {
            chain,
            table,
            head,
            token,
            running,
        }
    }

    /// Waits until the tracker has published block `n`, and returns it.
    async fn published(&mut self, n: BlockNumber) -> BlockRef {
        let at_n = |head: &Option<BlockRef>| head.is_some_and(|head| head.number == n);
        within(self.head.wait_for(at_n)).await.unwrap().unwrap()
    }

    /// The lowest block the node was asked about since the last call.
    fn lowest_asked(&self) -> Option<BlockNumber> {
        self.chain.source().take_asked().into_iter().min()
    }

    async fn stop(self) {
        self.token.cancel();
        within(self.running).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn the_tracker_publishes_the_block_the_node_finalized_and_stores_its_number_and_time() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let store = support::test_db().await;
    let mut tracker = Tracker::start(recorded(), &[row(490, 9_478_217)], &store);
    let gate = Gate::new(RpcLimits::default(), "test");
    let finalized = tracker.chain.source().finalized_head(&gate).await.unwrap();

    let published = tracker.published(HEAD).await;
    let (chain_time, _) = tracker.chain.timestamp(finalized).await.unwrap();
    tracker.stop().await;

    assert_eq!(published, finalized);
    assert_ne!(finalized.hash.0, [0; 32]);
    let stored = store.chain_head().await.unwrap().unwrap();
    assert_eq!((stored.number, stored.ts), (HEAD, chain_time));
    let metrics = snapshotter.snapshot().into_vec();
    let gauge = |name| match support::recorded(&metrics, name, &[]) {
        Some(DebugValue::Gauge(value)) => Some(value.0),
        _ => None,
    };
    assert_eq!(
        gauge("bt_chain_finalized_block"),
        Some(f64::from(HEAD.get()))
    );
    assert_eq!(
        gauge("bt_chain_finalized_timestamp_seconds"),
        Some(chain_time.0.timestamp().to_f64())
    );
}

#[tokio::test]
async fn a_head_with_the_spec_the_table_expects_reads_nothing_below_the_head_before_it() {
    let store = support::test_db().await;
    let told_by_the_head = [row(490, 9_478_217)];
    store.insert_specs(&told_by_the_head).await.unwrap();
    let source = recorded();
    source.set_head(FIRST);
    let mut tracker = Tracker::start(source, &told_by_the_head, &store);
    tracker.published(FIRST).await;
    tracker.lowest_asked();

    tracker.chain.source().set_head(UPGRADE);
    tracker.published(UPGRADE).await;
    let lowest_for_the_second_head = tracker.lowest_asked();
    tracker.chain.source().set_head(HEAD);
    tracker.published(HEAD).await;
    let lowest_for_the_third_head = tracker.lowest_asked();
    tracker.stop().await;

    // A poll that began before the head moved asks about the head before it.
    assert!(
        matches!(lowest_for_the_second_head, Some(n) if n >= FIRST),
        "{lowest_for_the_second_head:?}"
    );
    assert!(
        matches!(lowest_for_the_third_head, Some(n) if n >= UPGRADE),
        "{lowest_for_the_third_head:?}"
    );
    assert_eq!(store.specs().await.unwrap(), told_by_the_head);
    let stored = store.chain_head().await.unwrap();
    assert_eq!(stored.map(|head| head.number), Some(HEAD));
}

#[tokio::test]
async fn an_upgrade_between_two_polls_is_found_with_reads_only_between_them() {
    let store = support::test_db().await;
    let before = [row(488, 9_442_681)];
    store.insert_specs(&before).await.unwrap();
    let (_dir, source) = upgrading("two-polls");
    source.set_head(FIRST);
    let mut tracker = Tracker::start(source, &before, &store);
    let first = tracker.published(FIRST).await;
    tracker.lowest_asked();

    tracker.chain.source().set_head(HEAD);
    let head = tracker.published(HEAD).await;
    let lowest_asked = tracker.lowest_asked();
    let in_memory: Vec<_> = tracker.table.read().unwrap().rows().collect();
    tracker.stop().await;

    let after = [row(488, 9_442_681), row(490, UPGRADE.get())];
    assert_eq!(first.spec.state, SpecVersion::new(488));
    assert_eq!(head.spec.state, SpecVersion::new(490));
    assert_eq!(lowest_asked, Some(FIRST));
    assert_eq!(store.specs().await.unwrap(), after);
    assert_eq!(in_memory, after);
}

#[tokio::test]
async fn a_restart_searches_for_an_upgrade_from_the_head_the_last_run_stored() {
    let store = support::test_db().await;
    let before = [row(488, 9_442_681)];
    store.insert_specs(&before).await.unwrap();
    let stored_by_the_last_run = Head {
        number: FIRST,
        ts: support::block_ts(FIRST),
    };
    store
        .upsert_chain_head(&stored_by_the_last_run)
        .await
        .unwrap();
    let (_dir, source) = upgrading("restart");

    let mut tracker = Tracker::start(source, &before, &store);
    tracker.published(HEAD).await;
    let lowest_asked = tracker.lowest_asked();
    tracker.stop().await;

    assert_eq!(lowest_asked, Some(FIRST));
    assert_eq!(
        store.specs().await.unwrap(),
        [row(488, 9_442_681), row(490, UPGRADE.get())]
    );
}

/// After a restart against a node that lags, `chain_head` keeps the head the last run stored, so
/// lag figures do not shrink.
#[tokio::test]
async fn a_node_behind_the_stored_head_does_not_move_the_stored_head_back() {
    let store = support::test_db().await;
    let known = [row(490, 9_478_217)];
    store.insert_specs(&known).await.unwrap();
    let ahead = BlockNumber::new(HEAD.get() + 100);
    let stored_by_the_last_run = Head {
        number: ahead,
        ts: support::block_ts(ahead),
    };
    store
        .upsert_chain_head(&stored_by_the_last_run)
        .await
        .unwrap();

    let (events, _recording) = Events::record();
    let mut tracker = Tracker::start(recorded(), &known, &store);
    tracker.published(HEAD).await;
    tracker.stop().await;

    assert_eq!(
        store.chain_head().await.unwrap(),
        Some(stored_by_the_last_run)
    );
    assert_eq!(
        events.warnings_with("keeps its head"),
        [format!(
            "message=the node reports a finalized head below the one in chain_head, which \
             keeps its head block={} ",
            HEAD.get()
        )]
    );
}

#[tokio::test]
async fn a_first_start_searches_for_an_upgrade_from_the_last_row_of_the_table() {
    let store = support::test_db().await;
    let before = [row(488, 9_442_681)];
    store.insert_specs(&before).await.unwrap();
    let (_dir, source) = upgrading("first-start");

    let mut tracker = Tracker::start(source, &before, &store);
    tracker.published(HEAD).await;
    let lowest_asked = tracker.lowest_asked();
    tracker.stop().await;

    assert_eq!(lowest_asked, Some(BlockNumber::new(9_442_681)));
    assert_eq!(
        store.specs().await.unwrap(),
        [row(488, 9_442_681), row(490, UPGRADE.get())]
    );
}

#[tokio::test]
async fn an_empty_table_takes_every_row_of_the_seed_file_and_no_metadata() {
    let store = support::test_db().await;
    let seed: Vec<_> = VersionTable::seed().unwrap().rows().collect();

    let (loaded, _) = load_specs(&store).await.unwrap();
    load_specs(&store).await.unwrap();

    assert_eq!(seed.first(), Some(&row(219, 4_920_349)));
    assert_eq!(loaded.rows().collect::<Vec<_>>(), seed);
    assert_eq!(store.specs().await.unwrap(), seed);
    assert_eq!(store.runtimes().await.unwrap(), []);
}

/// An earlier version stored a row, with its metadata, only for each spec that a job read.
#[tokio::test]
async fn a_table_that_starts_at_a_seed_row_takes_the_seed_rows_it_lacks() {
    let store = support::test_db().await;
    let seed: Vec<_> = VersionTable::seed().unwrap().rows().collect();
    let in_the_seed = row(490, 9_478_217);
    let found_past_the_seed = row(499, 9_679_903);
    let metadata = fs::read(fixtures().join("metadata/490.scale")).unwrap();
    store
        .insert_specs(&[in_the_seed, found_past_the_seed])
        .await
        .unwrap();
    store.save_metadata(in_the_seed.1, &metadata).await.unwrap();

    let (loaded, _) = load_specs(&store).await.unwrap();

    let every_row: Vec<_> = seed.iter().copied().chain([found_past_the_seed]).collect();
    assert!(seed.contains(&in_the_seed));
    assert_eq!(loaded.rows().collect::<Vec<_>>(), every_row);
    assert_eq!(store.specs().await.unwrap(), every_row);
    assert_eq!(
        store.runtimes().await.unwrap(),
        [StoredRuntime {
            spec: in_the_seed.1,
            first_block: in_the_seed.0,
            metadata,
        }]
    );
}

#[tokio::test]
async fn a_table_that_only_the_head_filled_takes_no_seed_row() {
    let store = support::test_db().await;
    let told_by_the_head = [row(502, 9_695_241)];
    store.insert_specs(&told_by_the_head).await.unwrap();

    let (loaded, _) = load_specs(&store).await.unwrap();

    assert_eq!(loaded.rows().collect::<Vec<_>>(), told_by_the_head);
    assert_eq!(store.specs().await.unwrap(), told_by_the_head);
}

#[tokio::test]
async fn metadata_that_a_read_fetches_is_stored_and_the_next_run_does_not_fetch_it() {
    let store = support::test_db().await;
    let (_, runtimes) = load_specs(&store).await.unwrap();
    let (runtimes, fetched) = runtimes.report_fetched();
    let chain = support::chain(recorded()).with_runtimes(runtimes);
    let at = chain.block_ref(HEAD).await.unwrap();
    let token = CancellationToken::new();
    let mut supervisor = Supervisor::new(token.clone());
    supervisor.spawn_metadata_store(fetched, store.clone());
    let running = tokio::spawn(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT));

    chain.metadata(at, Decodes::Storage).await.unwrap();
    let stored = within(async {
        loop {
            let stored = store.runtimes().await.unwrap();
            if !stored.is_empty() {
                break stored;
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    token.cancel();
    within(running).await.unwrap().unwrap();
    let (_, next_run) = load_specs(&store).await.unwrap();
    let next_chain = support::chain(recorded()).with_runtimes(next_run);
    next_chain.metadata(at, Decodes::Storage).await.unwrap();

    assert_eq!(
        stored,
        [StoredRuntime {
            spec: SpecVersion::new(490),
            first_block: BlockNumber::new(9_478_217),
            metadata: fs::read(fixtures().join("metadata/490.scale")).unwrap(),
        }]
    );
    assert_eq!(
        chain.source().served(),
        [(HEAD.prev().unwrap(), SpecVersion::new(490))]
    );
    assert_eq!(next_chain.source().served(), []);
}

/// A runtime that a read fetches is compared with the stored runtime below it. Spec 459 returns
/// baskets with `weights` and spec 490 without, so the two differ in items the jobs read.
#[tokio::test]
async fn a_fetched_runtime_counts_each_item_whose_shape_changed_since_the_spec_below() {
    let recorder = metrics_util::debugging::DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let store = support::test_db().await;
    let (_, runtimes) = load_specs(&store).await.unwrap();
    let older = fs::read(fixtures().join("metadata/459.scale")).unwrap();
    store
        .save_metadata(SpecVersion::new(459), &older)
        .await
        .unwrap();
    let (runtimes, fetched) = runtimes.report_fetched();
    let chain = support::chain(recorded()).with_runtimes(runtimes);
    let at = chain.block_ref(HEAD).await.unwrap();
    let token = CancellationToken::new();
    let mut supervisor = Supervisor::new(token.clone());
    supervisor.spawn_metadata_store(fetched, store.clone());
    let running = tokio::spawn(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT));

    chain.metadata(at, Decodes::Storage).await.unwrap();
    within(async {
        while store.runtimes().await.unwrap().len() < 2 {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    token.cancel();
    within(running).await.unwrap().unwrap();

    let newer = fs::read(fixtures().join("metadata/490.scale")).unwrap();
    let items: Vec<Item> = READS.iter().chain(EVENTS).copied().collect();
    let expected = changes(
        &decode_metadata(&older).unwrap(),
        &decode_metadata(&newer).unwrap(),
        &items,
    );
    let counted = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find_map(|(key, _, _, value)| {
            (key.key().name() == "bt_runtime_shape_changes_total").then_some(value)
        });
    assert!(!expected.is_empty());
    assert_eq!(
        counted,
        Some(metrics_util::debugging::DebugValue::Counter(
            u64::try_from(expected.len()).unwrap()
        ))
    );
}

//! A migrated database of its own for each test, helpers that read and move a job's tables, and
//! a job over synthetic blocks.

pub use crate::db;

use bt_chain::{
    BlockSource, Chain, ChainError, FixtureSource, RetryPolicy, Retrying, RpcLimits, StorageQuery,
    TokenBucket, VersionTable,
};
use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, Checkpoint, Keeps, Schedule, SpecAt, SpecVersion,
    Start, Timestamp,
};
use bt_ingest::{BatchSettings, CommitRetry, Job, JobModes, ModeSettings, open_checkpoint};
use bt_store::{Store, StoreError};
use chrono::{TimeZone, Utc};
use metrics_util::CompositeKey;
use metrics_util::debugging::DebugValue;
use serde_json::Value;
use sqlx::{PgTransaction, Row};
use std::collections::BTreeMap;
use std::fmt::{self, Write};
use std::fs;
use std::future::{self, Future};
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::field::{Field, Visit};
use tracing::span;

const VOLATILE: [(&str, &str); 3] = [
    ("checkpoint", "updated_at"),
    ("checkpoint", "blocks_per_sec"),
    ("runtime_version", "fetched_at"),
];

/// A migrated database of its own.
pub async fn test_db() -> Store {
    db::migrated().await.0
}

/// A migrated database of its own, with its URL.
pub async fn test_db_with_url() -> (Store, String) {
    db::migrated().await
}

/// Every table in `public`, each as its rows in primary key order, a row as the JSON text of
/// its columns without the `VOLATILE` ones. A table the migrations add later is in the dump with
/// no change here, and a table without a primary key fails the dump.
pub async fn dump_tables(store: &Store) -> BTreeMap<String, Vec<String>> {
    let mut tx = store.begin().await.unwrap();
    let tables = sqlx::query(
        "SELECT c.relname::text AS name, quote_ident(c.relname) AS ident, \
             string_agg(quote_ident(a.attname), ', ' ORDER BY array_position(i.indkey::int2[], a.attnum)) AS key \
         FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary \
         LEFT JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = ANY(i.indkey) \
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') \
         GROUP BY c.relname",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    let mut dump = BTreeMap::new();
    for table in tables {
        let name: String = table.get("name");
        let ident: String = table.get("ident");
        let key: Option<String> = table.get("key");
        let key = key
            .ok_or_else(|| format!("{name} has no primary key to order its rows by"))
            .unwrap();
        let volatile: Vec<&str> = VOLATILE
            .iter()
            .filter(|(t, _)| *t == name)
            .map(|(_, column)| *column)
            .collect();
        let rows = sqlx::query_scalar(&format!(
            "SELECT (to_jsonb(t) - $1::text[])::text FROM {ident} t ORDER BY {key}"
        ))
        .bind(volatile)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        dump.insert(name, rows);
    }

    dump
}

/// Moves `worker`'s checkpoint back so that its next block is the one after `to`.
pub async fn rewind(store: &Store, worker: &str, to: BlockNumber) {
    let mut tx = store.begin().await.unwrap();
    let moved = sqlx::query("UPDATE checkpoint SET last_block = $2 WHERE worker = $1")
        .bind(worker)
        .bind(i32::try_from(to.get()).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(moved.rows_affected(), 1, "{worker} has no checkpoint");
    tx.commit().await.unwrap();
}

/// The longest a test waits for one step of a healthy run, which takes milliseconds.
pub const LIMIT: Duration = Duration::from_secs(10);

/// Runs `step`, and fails the test when it takes longer than `LIMIT`, so a step that hangs ends
/// the test.
pub async fn within<T>(step: impl Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, step)
        .await
        .expect("the step took longer than a healthy run")
}

/// A retry policy that a test on real time does not notice: a first wait of 1 ms, and an
/// operation that keeps failing gives up after 100 ms.
pub fn quick_retry() -> RetryPolicy {
    RetryPolicy {
        first: Duration::from_millis(1),
        give_up_after: Duration::from_millis(100),
        ..RetryPolicy::default()
    }
}

/// How a writer that a test runs by itself, with no `Chain`, makes a commit again.
pub fn commit_retry() -> CommitRetry {
    CommitRetry {
        policy: quick_retry(),
        retrying: Retrying::new(WORKER),
    }
}

/// A chain over `source` whose limits do not slow a test on real time: a cap on calls a second
/// that no test reaches, and `quick_retry`. Nothing cancels its calls.
pub fn chain<S: BlockSource>(source: S) -> Chain<S> {
    let limits = RpcLimits {
        rate: Arc::new(TokenBucket::new(NonZeroU32::MAX)),
        retry: quick_retry(),
        ..RpcLimits::default()
    };
    Chain::new(source, limits, CancellationToken::new())
}

/// A chain whose finalized head is block `head`, and whose every block `n` from 2 on has the
/// time `block_ts(n)`, so a block takes 12 s. It holds no other state.
pub fn timed_chain(head: u32) -> Chain<FixtureSource> {
    let every_block = VersionTable::parse("spec,first_block\n0,1\n").unwrap();
    let metadata = fs::read(fixtures().join("metadata/490.scale")).unwrap();
    let ms_at = |n: BlockNumber| u64::try_from(block_ts(n).0.timestamp_millis()).unwrap();
    let source = FixtureSource::synthetic(blocks(head..=head))
        .with_specs(every_block)
        .with_metadata(SpecVersion::new(0), metadata)
        .with_clock(ms_at);

    chain(source)
}

/// Opens `job`'s checkpoint as `ingest` does at its start, with `start` as `jobs.<name>.start`
/// and block `head` of a `timed_chain` as the finalized head.
pub async fn open<J: Job>(store: &Store, job: &J, start: Start, head: u32) -> Checkpoint {
    let at = block_ref(head);
    open_checkpoint(store, &timed_chain(head), job, start, at, None)
        .await
        .unwrap()
}

/// The folder of the recorded fixtures.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// The recorded state of `case`, as JSON.
pub fn recorded_state(case: &str) -> Value {
    let path = fixtures().join(format!("state/{case}.json"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// A chain over the recorded `case`, as it was recorded.
pub fn recorded_chain(case: &str) -> Chain<FixtureSource> {
    chain(FixtureSource::load(&fixtures(), &[case]).unwrap())
}

/// A temporary fixture folder with the recorded metadata and edited copies of recorded states.
/// Its name holds `tag` and the process id, so give each test its own tag. Dropping it removes
/// the folder.
pub struct EditedFixtures(PathBuf);

impl EditedFixtures {
    /// An empty folder named after `tag`.
    pub fn new(tag: &str) -> EditedFixtures {
        let dir = EditedFixtures(
            std::env::temp_dir().join(format!("bt-ingest-{tag}-{}", std::process::id())),
        );
        let _ = fs::remove_dir_all(&dir.0);
        fs::create_dir_all(dir.0.join("state")).unwrap();
        std::os::unix::fs::symlink(fixtures().join("metadata"), dir.0.join("metadata")).unwrap();
        dir
    }

    /// Writes the recorded state of `case` into the folder after `edit` changes it.
    pub fn edit(&self, case: &str, edit: impl FnOnce(&mut Value)) {
        let mut state = recorded_state(case);
        edit(&mut state);
        let path = self.0.join(format!("state/{case}.json"));
        fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    }

    /// The edited `cases`.
    pub fn source(&self, cases: &[&str]) -> FixtureSource {
        FixtureSource::load(&self.0, cases).unwrap()
    }

    /// A chain over the edited `cases`.
    pub fn chain(&self, cases: &[&str]) -> Chain<FixtureSource> {
        chain(self.source(cases))
    }
}

impl Drop for EditedFixtures {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The number that block `at` of a `FixtureSource::synthetic` holds under its one key.
pub async fn synthetic_number<S: BlockSource>(
    chain: &Chain<S>,
    at: BlockRef,
) -> Result<BlockNumber, ChainError> {
    let key = FixtureSource::SYNTHETIC_KEY.to_vec();
    let page = chain.storage(at, StorageQuery::Keys(vec![key])).await?;
    let (_, value) = page.entries.first().unwrap();
    let stored = u32::from_le_bytes(value.as_deref().unwrap().try_into().unwrap());

    Ok(BlockNumber::new(stored))
}

/// The worker name of `Recorder`.
pub const WORKER: &str = "test";

/// The time `Recorder` gives block `n`.
pub fn block_ts(n: BlockNumber) -> Timestamp {
    Timestamp(
        Utc.timestamp_opt(1_700_000_000 + 12 * i64::from(n.get()), 0)
            .unwrap(),
    )
}

/// The block numbers of `numbers`.
pub fn blocks(numbers: RangeInclusive<u32>) -> RangeInclusive<BlockNumber> {
    BlockNumber::new(*numbers.start())..=BlockNumber::new(*numbers.end())
}

/// Block `n` of a `FixtureSource::synthetic`.
pub fn block_ref(n: u32) -> BlockRef {
    let spec = SpecVersion::new(0);
    BlockRef {
        number: BlockNumber::new(n),
        hash: BlockHash([0; 32]),
        spec: SpecAt {
            executed_by: spec,
            state: spec,
        },
    }
}

/// Block `n` of a `FixtureSource::synthetic` as the head a `watch` holds.
pub fn head(n: u32) -> Option<BlockState> {
    let at = block_ref(n);
    Some(BlockState {
        at,
        ts: block_ts(at.number),
    })
}

/// Block `n` as `chain` serves it, as the head a `watch` holds.
pub async fn head_of<S: BlockSource>(chain: &Chain<S>, n: BlockNumber) -> Option<BlockState> {
    Some(BlockState {
        at: chain.block_ref(n).await.unwrap(),
        ts: block_ts(n),
    })
}

/// The same settings in both modes, for a test whose reads and commits do not depend on the
/// mode: `concurrency` blocks read at once, and commits that `batch` bounds.
pub fn in_every_mode(concurrency: NonZeroUsize, batch: BatchSettings) -> JobModes {
    let settings = ModeSettings { concurrency, batch };
    JobModes {
        backfill: settings,
        live: settings,
    }
}

/// A checkpoint of `WORKER` that no database holds, in live mode, whose next block is `next`.
pub fn checkpoint_before(next: BlockNumber) -> Checkpoint {
    let last_block = next.prev().unwrap();
    Checkpoint {
        worker: WORKER.to_owned(),
        start: Some(Start::Block(next)),
        start_block: next,
        start_block_ts: None,
        last_block,
        last_block_ts: None,
        target_block: None,
        blocks_per_sec: 0.0,
        updated_at: Timestamp(Default::default()),
    }
}

/// The checkpoint of the job named `WORKER`. Its first run creates the row in live mode with
/// `start` as its first block.
pub async fn checkpoint_at(store: &Store, start: BlockNumber) -> Checkpoint {
    store
        .create_checkpoint(WORKER, start, Start::Block(start))
        .await
        .unwrap();
    let job = Recorder::new(Schedule::EveryBlock);
    open(store, &job, Start::Block(start), start.get()).await
}

/// A job over `FixtureSource::synthetic` blocks. Its rows are the block number that the block's
/// one key holds, and it writes no table.
pub struct Recorder {
    /// The blocks the job reads.
    pub schedule: Schedule,
    /// Whether the job keeps history.
    pub keeps: Keeps,
    /// The block whose write fails.
    pub fail_at: Option<BlockNumber>,
    /// The block whose write never returns.
    pub stall_at: Option<BlockNumber>,
    /// The blocks read so far, in the order their reads ended.
    pub reads: watch::Sender<Vec<u32>>,
    /// The blocks `write` was given so far, in order.
    pub writes: watch::Sender<Vec<u32>>,
    /// How many blocks each batch `write` was given held.
    pub batches: watch::Sender<Vec<usize>>,
}

impl Recorder {
    /// A job over the blocks `schedule` selects that keeps history and never fails.
    pub fn new(schedule: Schedule) -> Self {
        Self {
            schedule,
            keeps: Keeps::History,
            fail_at: None,
            stall_at: None,
            reads: watch::Sender::new(Vec::new()),
            writes: watch::Sender::new(Vec::new()),
            batches: watch::Sender::new(Vec::new()),
        }
    }
}

impl Job for Recorder {
    const NAME: &'static str = WORKER;
    type Rows = BlockNumber;

    fn schedule(&self) -> Schedule {
        self.schedule
    }

    fn keeps(&self) -> Keeps {
        self.keeps
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<BlockNumber, ChainError> {
        let stored = synthetic_number(chain, at).await?;
        self.reads.send_modify(|reads| reads.push(stored.get()));
        Ok(stored)
    }

    fn block(rows: &BlockNumber) -> (BlockNumber, Timestamp) {
        (*rows, block_ts(*rows))
    }

    async fn write(
        &self,
        _: &mut PgTransaction<'_>,
        batch: &[BlockNumber],
    ) -> Result<(), StoreError> {
        self.writes
            .send_modify(|writes| writes.extend(batch.iter().map(|n| n.get())));
        self.batches
            .send_modify(|batches| batches.push(batch.len()));
        if batch.iter().any(|&n| Some(n) == self.stall_at) {
            return future::pending().await;
        }
        match batch.iter().find(|&&n| Some(n) == self.fail_at) {
            Some(n) => Err(StoreError::Overflow {
                column: "test",
                value: i128::from(n.get()),
            }),
            None => Ok(()),
        }
    }
}

/// The log events of the thread it is the default subscriber of, each as `name=value` fields
/// with a space after each. An event's text is its `message` field.
#[derive(Clone, Default)]
pub struct Events(Arc<Mutex<Vec<(tracing::Level, String)>>>);

impl Events {
    /// Records the events of this thread until the guard is dropped.
    pub fn record() -> (Events, Recording) {
        let events = Events::default();
        // While a process has one dispatcher, tracing decides once whether a callsite is on,
        // from the default of the thread that reaches it first. That can be the thread of a
        // test that records nothing, and the callsite is then off for this thread too. With a
        // second dispatcher alive, tracing asks every dispatcher.
        let second = tracing::Dispatch::new(events.clone());
        let default = tracing::subscriber::set_default(events.clone());
        let recording = Recording {
            _default: default,
            _second: second,
        };
        (events, recording)
    }

    /// The events recorded so far whose fields contain `text`.
    pub fn with(&self, text: &str) -> Vec<String> {
        let events = self.0.lock().unwrap();
        events
            .iter()
            .filter(|(_, event)| event.contains(text))
            .map(|(_, event)| event.clone())
            .collect()
    }

    /// Every event recorded so far, in order.
    pub fn all(&self) -> Vec<String> {
        let events = self.0.lock().unwrap();
        events.iter().map(|(_, event)| event.clone()).collect()
    }

    /// The warnings recorded so far whose fields contain `text`.
    pub fn warnings_with(&self, text: &str) -> Vec<String> {
        let events = self.0.lock().unwrap();
        events
            .iter()
            .filter(|(level, event)| *level == tracing::Level::WARN && event.contains(text))
            .map(|(_, event)| event.clone())
            .collect()
    }
}

/// Keeps an `Events` recording. Dropping it ends the recording.
pub struct Recording {
    _default: tracing::subscriber::DefaultGuard,
    _second: tracing::Dispatch,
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
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        let level = *event.metadata().level();
        self.0.lock().unwrap().push((level, fields.0));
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

/// What a `DebuggingRecorder` snapshot holds for each metric.
pub type Recorded = [(
    CompositeKey,
    Option<metrics::Unit>,
    Option<metrics::SharedString>,
    DebugValue,
)];

/// The value of the metric `name` with exactly the labels `labels`.
pub fn recorded<'a>(
    metrics: &'a Recorded,
    name: &str,
    labels: &[(&str, &str)],
) -> Option<&'a DebugValue> {
    let mut wanted = labels.to_vec();
    wanted.sort();
    metrics.iter().find_map(|(key, _, _, value)| {
        let key = key.key();
        let mut held: Vec<_> = key.labels().map(|l| (l.key(), l.value())).collect();
        held.sort();
        (key.name() == name && held == wanted).then_some(value)
    })
}

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `validators` job over recorded blocks, into a real database.

use bt_test_support::ingest as support;

use bt_chain::{Chain, FixtureSource};
use bt_domain::{
    Alpha, BlockHash, BlockNumber, BlockRef, BlockState, Coldkey, Hotkey, NetUid, RaoSum, SpecAt,
    SpecVersion, Start, Take, ValidatorRow, ValidatorSnapshot, ValidatorSubnetRow, Validators,
    validator_snapshot,
};
use bt_ingest::{
    DEFAULT_SHUTDOWN_TIMEOUT, Job, JobModes, ReadPlan, RunnerDeps, RunnerError, Supervisor, Task,
    TaskFailed, ValidatorsJob, run_range,
};
use bt_store::{Store, StoreError};
use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::sync::Arc;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// The storage key of `Timestamp.Now`.
const NOW_KEY: &str = "0xf0c365c3cf59d671eb72da0e7a4113c49f1f0515f462cdcf84e0f1d6045dfcbb";

struct Case {
    validators: &'static str,
    now_from: &'static str,
    block: u32,
}

const HEAD: Case = Case {
    validators: "validators_head",
    now_from: "prices_head",
    block: 9_490_000,
};

const BEFORE_432: Case = Case {
    validators: "validators_before_432",
    now_from: "identities_before_432",
    block: 8_636_200,
};

const DELEGATE_AT_HEAD: &str = "0x1066c2fab2f2dd0b95856f7e42c9ad69fc294f28c6337dd722174d3e449f2f76";

/// A folder with each case's validators state, moved to the case's block and given the
/// `Timestamp.Now` that `now_from` records at that block.
fn fixtures(tag: &str, cases: &[Case]) -> support::EditedFixtures {
    let dir = support::EditedFixtures::new(&format!("validators-{tag}"));
    for case in cases {
        dir.edit(case.validators, |state| {
            let other = support::recorded_state(case.now_from);
            assert_eq!(state["block"], other["block"], "{}", case.now_from);
            let now = other["storage"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["key"] == NOW_KEY)
                .unwrap()
                .clone();
            state["storage"].as_array_mut().unwrap().push(now);
            state["block"] = case.block.into();
        });
    }
    dir
}

fn chain(dir: &support::EditedFixtures, cases: &[Case]) -> Chain<FixtureSource> {
    let names: Vec<&str> = cases.iter().map(|case| case.validators).collect();
    dir.chain(&names)
}

async fn expected(chain: &Chain<FixtureSource>, case: &Case) -> ValidatorSnapshot {
    let at = chain.block_ref(BlockNumber::new(case.block)).await.unwrap();
    validator_snapshot(&chain.validator_inputs(at).await.unwrap()).unwrap()
}

async fn stored(store: &Store) -> (BTreeSet<BlockNumber>, ValidatorSnapshot) {
    let (mut blocks, rows): (BTreeSet<_>, Vec<_>) =
        store.validators().await.unwrap().into_iter().unzip();
    let (subnet_blocks, subnets): (BTreeSet<_>, Vec<_>) =
        store.validator_subnets().await.unwrap().into_iter().unzip();
    blocks.extend(subnet_blocks);
    (blocks, ValidatorSnapshot { rows, subnets })
}

fn at(block: u32) -> BTreeSet<BlockNumber> {
    BTreeSet::from([BlockNumber::new(block)])
}

fn hotkeys(s: &ValidatorSnapshot) -> BTreeSet<Hotkey> {
    s.rows.iter().map(|row| row.hotkey).collect()
}

#[tokio::test]
async fn the_job_stores_the_snapshot_of_its_block() {
    let dir = fixtures("head", &[HEAD]);
    let chain = chain(&dir, &[HEAD]);
    let snapshot = expected(&chain, &HEAD).await;
    let store = support::test_db().await;

    support::within(run_range(
        ValidatorsJob,
        chain,
        &store,
        support::blocks(9_490_000..=9_490_000),
    ))
    .await
    .unwrap();

    let (blocks, rows) = stored(&store).await;
    assert_eq!((blocks, &rows), (at(9_490_000), &snapshot));
    assert_eq!((rows.rows.len(), rows.subnets.len()), (1, 1));
    let (row, subnet) = (&rows.rows[0], &rows.subnets[0]);
    assert_eq!(format!("{:?}", row.hotkey), DELEGATE_AT_HEAD);
    assert_eq!((row.take, row.name.as_deref()), (Take::new(11_796), None));
    assert_eq!(
        (subnet.hotkey, subnet.netuid, subnet.alpha_stake),
        (row.hotkey, NetUid::new(62), Alpha::new(9_803_252_087))
    );
    let cp = store.checkpoint(ValidatorsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(9_490_000));
}

#[tokio::test]
async fn a_later_snapshot_replaces_the_earlier_one() {
    let dir = fixtures("replace", &[BEFORE_432, HEAD]);
    let chain = || chain(&dir, &[BEFORE_432, HEAD]);
    let earlier = expected(&chain(), &BEFORE_432).await;
    let later = expected(&chain(), &HEAD).await;
    let store = support::test_db().await;
    assert_eq!((earlier.rows.len(), later.rows.len()), (2, 1));
    assert!(hotkeys(&earlier).is_disjoint(&hotkeys(&later)));

    support::within(run_range(
        ValidatorsJob,
        chain(),
        &store,
        support::blocks(8_636_200..=8_636_200),
    ))
    .await
    .unwrap();
    assert_eq!(stored(&store).await, (at(8_636_200), earlier));
    support::within(run_range(
        ValidatorsJob,
        chain(),
        &store,
        support::blocks(8_636_200..=9_490_000),
    ))
    .await
    .unwrap();

    assert_eq!(stored(&store).await, (at(9_490_000), later));
}

/// Two processes run the job on one database. The first opens its checkpoint and reads the
/// snapshot of block 8,636,200. Before it commits, the second commits the snapshot of block
/// 9,490,000.
#[tokio::test]
async fn a_writer_that_fell_behind_fails_and_the_newer_snapshot_stays() {
    let dir = fixtures("stale", &[BEFORE_432, HEAD]);
    let chain = || chain(&dir, &[BEFORE_432, HEAD]);
    let later = expected(&chain(), &HEAD).await;
    let store = support::test_db().await;
    let behind = BlockNumber::new(BEFORE_432.block);
    let opened_behind = support::open(&store, &ValidatorsJob, Start::Head, behind.get()).await;
    support::within(run_range(
        ValidatorsJob,
        chain(),
        &store,
        support::blocks(8_636_200..=9_490_000),
    ))
    .await
    .unwrap();

    let (_heads, head) = watch::channel(support::head_of(&chain(), behind).await);
    let deps = RunnerDeps {
        chain: Arc::new(chain()),
        store: store.clone(),
        head,
    };
    let plan = ReadPlan {
        from: opened_behind,
        until: Some(behind),
    };
    let mut first = Supervisor::new(CancellationToken::new());
    first.spawn_job(
        ValidatorsJob,
        deps,
        plan,
        JobModes::default(),
        NonZeroUsize::MIN,
        support::quick_retry(),
    );
    let ended = support::within(first.run(DEFAULT_SHUTDOWN_TIMEOUT)).await;

    assert!(
        matches!(
            ended,
            Err(TaskFailed {
                task: Task::Write { job: "validators" },
                error: RunnerError::Store(StoreError::StaleCommit { worker: "validators", stored, batch }),
            }) if stored == BlockNumber::new(9_490_000) && batch == behind
        ),
        "{ended:?}"
    );
    assert_eq!(stored(&store).await, (at(9_490_000), later));
    let cp = store.checkpoint(ValidatorsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(9_490_000));
}

fn snapshot_at(block: u32, hotkey: u8, stake: u128) -> Validators {
    Validators {
        state: BlockState {
            at: BlockRef {
                number: BlockNumber::new(block),
                hash: BlockHash([7; 32]),
                spec: SpecAt {
                    executed_by: SpecVersion::new(490),
                    state: SpecVersion::new(490),
                },
            },
            ts: support::block_ts(BlockNumber::new(block)),
        },
        snapshot: ValidatorSnapshot {
            rows: vec![ValidatorRow {
                hotkey: Hotkey::new([hotkey; 32]),
                owner: Some(Coldkey::new([hotkey + 1; 32])),
                name: None,
                take: Take::new(11_796),
                weighted_stake: RaoSum::new(stake),
                nominators: 1,
                active_subnets: 1,
            }],
            subnets: vec![ValidatorSubnetRow {
                hotkey: Hotkey::new([hotkey; 32]),
                netuid: NetUid::new(1),
                alpha_stake: Alpha::new(5),
            }],
        },
    }
}

#[tokio::test]
async fn a_batch_of_two_snapshots_stores_only_the_second() {
    let store = support::test_db().await;
    let (first, second) = (snapshot_at(9_490_000, 1, 10), snapshot_at(9_490_100, 3, 20));
    let mut tx = store.begin().await.unwrap();

    ValidatorsJob
        .write(&mut tx, &[first, second.clone()])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(stored(&store).await, (at(9_490_100), second.snapshot));
}

#[tokio::test]
async fn an_empty_batch_keeps_the_stored_snapshot() {
    let store = support::test_db().await;
    let kept = snapshot_at(9_490_000, 1, 10);
    let mut tx = store.begin().await.unwrap();
    ValidatorsJob
        .write(&mut tx, std::slice::from_ref(&kept))
        .await
        .unwrap();
    ValidatorsJob.write(&mut tx, &[]).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(stored(&store).await, (at(9_490_000), kept.snapshot));
}

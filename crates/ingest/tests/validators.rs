#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `validators` job over recorded blocks, into a real database.

mod support;

use bt_chain::{Chain, FixtureSource};
use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, Coldkey, Hotkey, NetUid, SpecAt, SpecVersion,
    ValidatorRow, ValidatorSnapshot, ValidatorSubnetRow, Validators, validator_snapshot,
};
use bt_ingest::{Job, ValidatorsJob, run_range};
use bt_store::Store;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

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

struct Fixtures(PathBuf);

impl Fixtures {
    fn new(name: &str, cases: &[Case]) -> Fixtures {
        let recorded = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
        let dir = Fixtures(std::env::temp_dir().join(format!(
            "bt-ingest-validators-{name}-{}",
            std::process::id()
        )));
        let _ = fs::remove_dir_all(&dir.0);
        fs::create_dir_all(dir.0.join("state")).unwrap();
        std::os::unix::fs::symlink(recorded.join("metadata"), dir.0.join("metadata")).unwrap();

        let read = |case: &str| -> Value {
            let path = recorded.join(format!("state/{case}.json"));
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
        };
        for case in cases {
            let mut fixture = read(case.validators);
            let other = read(case.now_from);
            assert_eq!(fixture["block"], other["block"], "{}", case.now_from);
            let now = other["storage"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["key"] == NOW_KEY)
                .unwrap()
                .clone();
            fixture["storage"].as_array_mut().unwrap().push(now);
            fixture["block"] = case.block.into();
            let path = dir.0.join(format!("state/{}.json", case.validators));
            fs::write(path, serde_json::to_vec(&fixture).unwrap()).unwrap();
        }
        dir
    }

    fn chain(&self, cases: &[Case]) -> Chain<FixtureSource> {
        let names: Vec<&str> = cases.iter().map(|case| case.validators).collect();
        support::chain(FixtureSource::load(&self.0, &names).unwrap())
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
    let dir = Fixtures::new("head", &[HEAD]);
    let chain = dir.chain(&[HEAD]);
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
    assert_eq!((row.take, row.name.as_deref()), (11_796, None));
    assert_eq!(
        (subnet.hotkey, subnet.netuid, subnet.alpha_stake),
        (row.hotkey, NetUid::new(62), 9_803_252_087)
    );
    let cp = store.checkpoint(ValidatorsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(9_490_000));
}

#[tokio::test]
async fn a_later_snapshot_replaces_the_earlier_one() {
    let dir = Fixtures::new("replace", &[BEFORE_432, HEAD]);
    let chain = || dir.chain(&[BEFORE_432, HEAD]);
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
                take: 11_796,
                global_weighted_stake: stake,
                global_nominators: 1,
                active_subnets: 1,
            }],
            subnets: vec![ValidatorSubnetRow {
                hotkey: Hotkey::new([hotkey; 32]),
                netuid: NetUid::new(1),
                alpha_stake: 5,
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

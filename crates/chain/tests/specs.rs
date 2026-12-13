//! Learns runtime upgrades from the head, and fetches a spec's metadata when a read first needs
//! it, offline.

use bt_chain::{
    Chain, Decodes, FetchedMetadata, FixtureSource, RpcLimits, Runtimes, Subtensor, VersionTable,
};
use bt_domain::{BlockHash, BlockNumber, BlockRef, SpecAt, SpecVersion, StoredRuntime};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

const CASE: &str = "prices_upgrade_block_9478217";
/// The upgrade block of spec 490, which spec 488 executed.
const UPGRADE: BlockNumber = BlockNumber::new(9_478_217);

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn metadata_file(spec: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(fs::read(fixtures().join(format!("metadata/{spec}.scale")))?)
}

fn fetched(spec: u32) -> Result<FetchedMetadata, Box<dyn Error>> {
    Ok(FetchedMetadata {
        spec: SpecVersion::new(spec),
        metadata: metadata_file(spec)?,
    })
}

fn chain(source: FixtureSource, runtimes: Runtimes) -> Chain<FixtureSource> {
    Chain::new(source, RpcLimits::default(), CancellationToken::new()).with_runtimes(runtimes)
}

fn reported(fetched: &mut UnboundedReceiver<FetchedMetadata>) -> Vec<FetchedMetadata> {
    std::iter::from_fn(|| fetched.try_recv().ok()).collect()
}

fn row(spec: u32, block: u32) -> (BlockNumber, SpecVersion) {
    (BlockNumber::new(block), SpecVersion::new(spec))
}

#[tokio::test]
async fn a_head_past_an_upgrade_gives_the_upgrade_block_and_fetches_no_metadata() -> TestResult {
    let chain_specs = VersionTable::parse("spec,first_block\n488,1\n490,1234\n")?;
    let source = FixtureSource::load(&fixtures(), &[CASE])?.with_specs(chain_specs);
    let chain = chain(source, Runtimes::default());
    let table = VersionTable::parse("spec,first_block\n488,1\n")?;
    let head = chain.block_ref(BlockNumber::new(1_500)).await?;
    chain.source().take_asked();

    let found = chain
        .upgrades_to(&table, Some(BlockNumber::new(1_000)), head)
        .await?;

    assert_eq!(found, [row(490, 1_234)]);
    let asked = chain.source().take_asked();
    assert_eq!(asked.iter().min(), Some(&BlockNumber::new(1_000)));
    assert_eq!(asked.iter().max(), Some(&BlockNumber::new(1_500)));
    assert_eq!(chain.source().served(), []);
    Ok(())
}

#[tokio::test]
async fn metadata_is_fetched_at_the_block_a_read_decodes_and_reported_once() -> TestResult {
    let source = FixtureSource::load(&fixtures(), &[CASE])?;
    let (runtimes, mut fetched_by_reads) = Runtimes::default().report_fetched();
    let chain = chain(source, runtimes);
    let at = chain.block_ref(UPGRADE).await?;

    let (storage_spec, _) = chain.metadata(at, Decodes::Storage).await?;
    let (api_spec, _) = chain.metadata(at, Decodes::RuntimeApi).await?;
    let first_reads = reported(&mut fetched_by_reads);
    chain.metadata(at, Decodes::Storage).await?;
    chain.metadata(at, Decodes::RuntimeApi).await?;

    assert_eq!(
        (storage_spec, api_spec),
        (SpecVersion::new(488), SpecVersion::new(490))
    );
    assert_eq!(first_reads, [fetched(488)?, fetched(490)?]);
    assert_eq!(reported(&mut fetched_by_reads), []);
    assert_eq!(
        chain.source().served(),
        [
            (UPGRADE.prev().ok_or("block 0")?, SpecVersion::new(488)),
            (UPGRADE, SpecVersion::new(490)),
        ],
        "each spec's metadata is fetched once, at the block the read is for"
    );
    Ok(())
}

#[tokio::test]
async fn stored_metadata_is_not_fetched_again() -> TestResult {
    let source = FixtureSource::load(&fixtures(), &[CASE])?;
    let stored = StoredRuntime {
        spec: SpecVersion::new(488),
        first_block: BlockNumber::new(9_442_681),
        metadata: metadata_file(488)?,
    };
    let (runtimes, mut fetched_by_reads) = Runtimes::from_stored(vec![stored]).report_fetched();
    let chain = chain(source, runtimes);
    let at = chain.block_ref(UPGRADE).await?;

    chain.metadata(at, Decodes::Storage).await?;
    chain.metadata(at, Decodes::RuntimeApi).await?;

    assert_eq!(reported(&mut fetched_by_reads), [fetched(490)?]);
    assert_eq!(chain.source().served(), [(UPGRADE, SpecVersion::new(490))]);
    Ok(())
}

#[tokio::test]
async fn reads_that_miss_one_spec_at_the_same_time_fetch_it_once() -> TestResult {
    let call_time = Duration::from_millis(5);
    let source = FixtureSource::load(&fixtures(), &[CASE])?.with_latency(call_time..=call_time);
    let (runtimes, mut fetched_by_reads) = Runtimes::default().report_fetched();
    let chain = chain(source, runtimes);
    let at = chain.block_ref(UPGRADE).await?;

    let read = || chain.metadata(at, Decodes::RuntimeApi);
    let (a, b, c, d) = tokio::join!(read(), read(), read(), read());

    for (spec, _) in [a?, b?, c?, d?] {
        assert_eq!(spec, SpecVersion::new(490));
    }
    assert_eq!(chain.source().served(), [(UPGRADE, SpecVersion::new(490))]);
    assert_eq!(reported(&mut fetched_by_reads), [fetched(490)?]);
    Ok(())
}

/// A block whose two specs are both `spec`. Its stored metadata is all a read of it decodes.
fn block_of(spec: u32) -> BlockRef {
    BlockRef {
        number: UPGRADE,
        hash: BlockHash([0; 32]),
        spec: SpecAt {
            executed_by: SpecVersion::new(spec),
            state: SpecVersion::new(spec),
        },
    }
}

/// The stored runtimes are decoded when a read needs one, and the cache holds at most its
/// capacity, dropping the spec used least recently.
#[tokio::test]
async fn the_cache_decodes_a_stored_runtime_on_a_miss_and_keeps_at_most_its_capacity() -> TestResult
{
    let stored = [475, 488, 490]
        .into_iter()
        .map(|spec| {
            Ok(StoredRuntime {
                spec: SpecVersion::new(spec),
                first_block: BlockNumber::new(0),
                metadata: metadata_file(spec)?,
            })
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let runtimes = Runtimes::from_stored(stored).with_capacity(2);
    let at_start = (runtimes.decoded(), runtimes.decodes());
    let chain = chain(FixtureSource::load(&fixtures(), &[CASE])?, runtimes.clone());

    for spec in [475, 488, 488, 490, 475] {
        chain.metadata(block_of(spec), Decodes::Storage).await?;
    }

    assert_eq!(at_start, (vec![], 0));
    assert_eq!(
        runtimes.decoded(),
        [SpecVersion::new(490), SpecVersion::new(475)]
    );
    assert_eq!(
        runtimes.decodes(),
        4,
        "475 was dropped for 490 and decoded again"
    );
    assert_eq!(chain.source().served(), []);
    Ok(())
}

/// The event decoder reads the one spec table, so a spec the head tracker adds later decodes
/// the blocks it executed.
#[test]
fn the_event_decoder_sees_a_spec_added_to_the_table_after_it_was_built() -> TestResult {
    use subxt::config::Config;
    let table = Arc::new(RwLock::new(VersionTable::parse(
        "spec,first_block\n488,9442681\n",
    )?));
    let events = Subtensor::new(Arc::clone(&table));
    let after_the_upgrade = u64::from(UPGRADE.get()) + 1;
    let before = events.spec_and_transaction_version_for_block_number(after_the_upgrade);

    table
        .write()
        .map_err(|_| "poisoned")?
        .add(SpecVersion::new(490), UPGRADE)?;
    let after = events.spec_and_transaction_version_for_block_number(after_the_upgrade);

    assert_eq!((before, after), (Some((488, 1)), Some((490, 1))));
    Ok(())
}

/// An earlier run could store a spec's metadata under the spec before it. The metadata declares
/// its own spec, so a read refuses it before it decodes anything with it.
#[tokio::test]
async fn stored_metadata_that_declares_another_spec_is_refused() -> TestResult {
    let stored = StoredRuntime {
        spec: SpecVersion::new(488),
        first_block: BlockNumber::new(9_442_681),
        metadata: metadata_file(490)?,
    };
    let runtimes = Runtimes::from_stored(vec![stored]);
    let chain = chain(FixtureSource::load(&fixtures(), &[CASE])?, runtimes.clone());

    let refused = chain.metadata(block_of(488), Decodes::Storage).await;

    let Err(err) = refused else {
        panic!("metadata of spec 490 was used as that of spec 488")
    };
    assert_eq!(
        err.to_string(),
        "runtime_version stores metadata for spec 488 that declares spec 490. Clear it as \
         docs/operations.md says, and the next run fetches it again"
    );
    assert_eq!(runtimes.decoded(), []);
    assert_eq!(chain.source().served(), []);
    Ok(())
}

/// A read that retries the fetch of one spec's metadata, here because the node keeps dropping
/// the call at the parent block, holds up no fetch of another spec, such as the head tracker's.
#[tokio::test]
async fn a_fetch_that_retries_does_not_hold_up_the_fetch_of_another_spec() -> TestResult {
    let parent = UPGRADE.prev().ok_or("block 0")?;
    let source = FixtureSource::load(&fixtures(), &[CASE])?.fail_at(parent);
    let chain = chain(source, Runtimes::default());
    let at = chain.block_ref(UPGRADE).await?;
    let retrying = chain.metadata(at, Decodes::Storage);
    tokio::pin!(retrying);

    let other = tokio::select! {
        biased;
        stuck = &mut retrying => panic!("the fetch at a failing block ended: {stuck:?}"),
        other = tokio::time::timeout(Duration::from_secs(5), chain.metadata(at, Decodes::RuntimeApi)) => other,
    };

    let (spec, _) = other.map_err(|_| "the fetch of spec 490 waited for that of spec 488")??;
    assert_eq!(spec, SpecVersion::new(490));
    Ok(())
}

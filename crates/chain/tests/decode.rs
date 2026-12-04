//! Decodes recorded blocks offline, through `Chain<FixtureSource>`.

use bt_chain::{
    Chain, DecodeError, DecodeKind, Decodes, FixtureError, FixtureSource, RuntimeCall, StakeAdded,
    Subtensor, VersionTable, stake_added_at,
};
use bt_domain::{
    Baskets, BlockNumber, Epochs, Hotkey, Identities, PriceSource, Prices, SpecAt, SpecVersion,
    ValidatorInputs,
};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use subxt::config::Config;
use subxt::ext::codec::{Decode, Encode};
use subxt::ext::frame_decode::runtime_apis::decode_runtime_api_response;
use subxt::ext::frame_metadata::{RuntimeMetadata, RuntimeMetadataPrefixed};
use subxt::ext::scale_decode::{DecodeAsType, IntoVisitor};

type TestResult = Result<(), Box<dyn Error>>;

/// The upgrade block of spec 490, which spec 488 executed.
const UPGRADE_490: u32 = 9_478_217;

/// The upgrade block of spec 257, which spec 252 executed. Its `StakeAdded` have 5 fields.
const UPGRADE_257: u32 = 5_228_683;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// A `Chain` over the repository's `fixtures/`, holding only `cases`.
fn chain(cases: &[&str]) -> Result<Chain<FixtureSource>, FixtureError> {
    Ok(Chain::new(FixtureSource::load(&fixtures(), cases)?))
}

/// Runs `Chain::prices` at `block` over the fixtures in `dir`, holding only `case`.
async fn prices_in(dir: &Path, case: &str, block: u32) -> Result<Prices, Box<dyn Error>> {
    let chain = Chain::new(FixtureSource::load(dir, &[case])?);
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    Ok(chain.prices(at).await?)
}

/// Runs `Chain::prices` at `block` over the repository's fixture `case`.
async fn prices(case: &str, block: u32) -> Result<Prices, Box<dyn Error>> {
    prices_in(&fixtures(), case, block).await
}

/// Runs `Chain::epochs` at `block` over the repository's fixture `case`.
async fn epochs(case: &str, block: u32) -> Result<Epochs, Box<dyn Error>> {
    let chain = chain(&[case])?;
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    Ok(chain.epochs(at).await?)
}

#[tokio::test]
async fn spec_233_block_state() -> TestResult {
    let chain = chain(&["spec_233_block_state"])?;
    let at = chain.block_ref(BlockNumber::new(4_920_351)).await?;
    insta::assert_debug_snapshot!(chain.block_state(at).await?);
    Ok(())
}

#[tokio::test]
async fn prices_upgrade_block_4920350() -> TestResult {
    let prices = prices("prices_upgrade_block_4920350", 4_920_350).await?;
    assert!(prices.points.is_empty(), "{:?}", prices.points);
    insta::assert_debug_snapshot!(prices);
    Ok(())
}

#[tokio::test]
async fn prices_233() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_233", 4_920_351).await?);
    Ok(())
}

#[tokio::test]
async fn prices_before_290() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_before_290", 5_947_547).await?);
    Ok(())
}

#[tokio::test]
async fn prices_from_290() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_from_290", 5_947_549).await?);
    Ok(())
}

#[tokio::test]
async fn prices_before_391() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_before_391", 7_782_856).await?);
    Ok(())
}

#[tokio::test]
async fn prices_from_391() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_from_391", 7_782_858).await?);
    Ok(())
}

#[tokio::test]
async fn prices_before_423() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_before_423", 8_486_592).await?);
    Ok(())
}

#[tokio::test]
async fn prices_from_423() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_from_423", 8_486_594).await?);
    Ok(())
}

#[tokio::test]
async fn prices_upgrade_block_9478217() -> TestResult {
    let chain = chain(&["prices_upgrade_block_9478217"])?;
    let block = BlockNumber::new(UPGRADE_490);
    let at = chain.block_ref(block).await?;
    let prices = chain.prices(at).await?;

    let parent = BlockNumber::new(UPGRADE_490 - 1);
    assert_eq!(
        chain.source().served(),
        [
            (block, SpecVersion::new(490)),
            (parent, SpecVersion::new(488)),
        ]
    );
    assert_eq!(prices.source, PriceSource::AllSubnetsApi);
    insta::assert_debug_snapshot!(prices);
    Ok(())
}

#[tokio::test]
async fn prices_head() -> TestResult {
    insta::assert_debug_snapshot!(prices("prices_head", 9_490_000).await?);
    Ok(())
}

/// A directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Removes the `SubtensorModule` storage entry `entry` from V15 or V16 metadata.
fn drop_storage_entry(md: &mut RuntimeMetadata, entry: &str) -> Result<(), Box<dyn Error>> {
    const PALLET: &str = "SubtensorModule";
    let removed = match md {
        RuntimeMetadata::V15(v15) => {
            let storage = v15
                .pallets
                .iter_mut()
                .find(|p| p.name == PALLET)
                .and_then(|p| p.storage.as_mut())
                .ok_or("no SubtensorModule storage")?;
            let before = storage.entries.len();
            storage.entries.retain(|e| e.name != entry);
            before - storage.entries.len()
        }
        RuntimeMetadata::V16(v16) => {
            let storage = v16
                .pallets
                .iter_mut()
                .find(|p| p.name == PALLET)
                .and_then(|p| p.storage.as_mut())
                .ok_or("no SubtensorModule storage")?;
            let before = storage.entries.len();
            storage.entries.retain(|e| e.name != entry);
            before - storage.entries.len()
        }
        _ => return Err("the metadata is neither V15 nor V16".into()),
    };
    assert_eq!(removed, 1, "{entry} is declared once");
    Ok(())
}

/// A copy of the fixture `case` and the metadata of `specs`, where the metadata of `trimmed` does
/// not declare the storage entry `entry`.
fn fixtures_without(
    case: &str,
    specs: &[u32],
    trimmed: u32,
    entry: &str,
) -> Result<TempDir, Box<dyn Error>> {
    let dir = TempDir(std::env::temp_dir().join(format!(
        "bt-chain-{case}-without-{entry}-{}",
        std::process::id()
    )));
    fs::create_dir_all(dir.0.join("state"))?;
    fs::create_dir_all(dir.0.join("metadata"))?;
    let state = format!("state/{case}.json");
    fs::copy(fixtures().join(&state), dir.0.join(&state))?;
    for spec in specs {
        let md = format!("metadata/{spec}.scale");
        fs::copy(fixtures().join(&md), dir.0.join(&md))?;
    }

    let md = format!("metadata/{trimmed}.scale");
    let bytes = fs::read(fixtures().join(&md))?;
    let mut prefixed = RuntimeMetadataPrefixed::decode(&mut bytes.as_slice())?;
    drop_storage_entry(&mut prefixed.1, entry)?;
    fs::write(dir.0.join(&md), prefixed.encode())?;
    Ok(dir)
}

#[tokio::test]
async fn upgrade_block_storage_metadata_9478217() -> TestResult {
    const CASE: &str = "prices_upgrade_block_9478217";
    let dir = fixtures_without(CASE, &[488], 490, "SubnetTAO")?;
    let prices = prices_in(&dir.0, CASE, UPGRADE_490).await?;
    assert_eq!(prices.points.len(), 128);
    Ok(())
}

/// Decodes the `StakeAdded` of block 5,228,683 with the metadata a read of kind `of` uses,
/// registered under spec 252, the spec that executed the block.
async fn stake_added_upgrade_257(
    of: Decodes,
) -> Result<Result<Vec<StakeAdded>, DecodeError>, Box<dyn Error>> {
    let chain = chain(&["stake_added_5228683"])?;
    let at = chain.block_ref(BlockNumber::new(UPGRADE_257)).await?;
    assert_eq!(
        at.spec,
        SpecAt {
            executed_by: SpecVersion::new(252),
            state: SpecVersion::new(257),
        }
    );
    let (_, md) = chain.metadata(at, of).await?;
    let cfg = Subtensor::new(&VersionTable::seed()?);
    cfg.set_metadata_for_spec_version(252, md);
    Ok(stake_added_at(cfg, at.number, chain.raw_events(at).await?))
}

#[tokio::test]
async fn parent_metadata_decodes_upgrade_block() -> TestResult {
    let stakes = stake_added_upgrade_257(Decodes::Storage).await??;
    assert_eq!(stakes.len(), 4);
    assert!(stakes.iter().all(|s| s.fee.is_none()), "{stakes:?}");
    insta::assert_debug_snapshot!(stakes);
    Ok(())
}

#[tokio::test]
async fn own_metadata_rejects_upgrade_block() -> TestResult {
    let err = stake_added_upgrade_257(Decodes::RuntimeApi)
        .await?
        .expect_err("spec 257's metadata decoded the events of block 5,228,683");
    assert_eq!(err.kind, DecodeKind::Event);
    Ok(())
}

#[tokio::test]
async fn epochs_pre_261() -> TestResult {
    let epochs = epochs("epochs_pre_261", 4_999_997).await?;
    assert!(!epochs.dividends.is_empty());
    assert!(epochs.dividends.iter().all(|d| d.dividend != 0));
    assert!(epochs.dividends.iter().all(|d| d.stake_at_epoch.is_none()));
    insta::assert_debug_snapshot!(epochs);
    Ok(())
}

#[tokio::test]
async fn epochs_without_alpha_dividends_declared() -> TestResult {
    const CASE: &str = "epochs_pre_261";
    let dir = fixtures_without(CASE, &[], 244, "AlphaDividendsPerSubnet")?;
    let chain = Chain::new(FixtureSource::load(&dir.0, &[CASE])?);
    let at = chain.block_ref(BlockNumber::new(4_999_997)).await?;
    let epochs = chain.epochs(at).await?;
    assert_eq!(epochs.dividends, []);
    Ok(())
}

#[tokio::test]
async fn epochs_upgrade_block_4920350() -> TestResult {
    let epochs = epochs("epochs_upgrade_block_4920350", 4_920_350).await?;
    assert_eq!(epochs.dividends, []);
    insta::assert_debug_snapshot!(epochs);
    Ok(())
}

#[tokio::test]
async fn epochs_before_432() -> TestResult {
    let epochs = epochs("epochs_before_432", 8_636_145).await?;
    assert!(!epochs.dividends.is_empty());
    assert!(epochs.dividends.iter().all(|d| d.dividend != 0));
    assert!(epochs.dividends.iter().all(|d| d.stake_at_epoch.is_some()));
    insta::assert_debug_snapshot!(epochs);
    Ok(())
}

#[tokio::test]
async fn epochs_post_261() -> TestResult {
    let epochs = epochs("epochs_post_261", 9_260_479).await?;
    assert!(!epochs.dividends.is_empty());
    assert!(epochs.dividends.iter().all(|d| d.dividend != 0));
    assert!(epochs.dividends.iter().all(|d| d.stake_at_epoch.is_some()));
    insta::assert_debug_snapshot!(epochs);
    Ok(())
}

/// Runs `Chain::baskets` at `block` over the repository's fixture `case`.
async fn baskets(case: &str, block: u32) -> Result<Baskets, Box<dyn Error>> {
    let chain = chain(&[case])?;
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    Ok(chain.baskets(at).await?)
}

/// The shape of spec 441 to 459, which `Chain::baskets` has no field for.
#[derive(DecodeAsType)]
#[decode_as_type(crate_path = "subxt::ext::scale_decode")]
struct BasketWithWeights {
    hotkey: Hotkey,
    nav_tao: u64,
    shares: u64,
    weights: Vec<(u16, u16)>,
}

/// Decodes the recorded `get_all_validator_baskets` result of `block` with the weights field.
async fn recorded_baskets_with_weights(
    case: &str,
    block: u32,
) -> Result<Vec<BasketWithWeights>, Box<dyn Error>> {
    const API: &str = "BetaBasketRuntimeApi";
    const METHOD: &str = "get_all_validator_baskets";
    let chain = chain(&[case])?;
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    let (_, md) = chain.metadata(at, Decodes::RuntimeApi).await?;
    let call = RuntimeCall {
        name: format!("{API}_{METHOD}"),
        args: Vec::new(),
    };
    let bytes = chain.runtime_api(at, call).await?;
    let mut cursor = &bytes[..];
    let decoded = decode_runtime_api_response(
        API,
        METHOD,
        &mut cursor,
        &*md,
        md.types(),
        Vec::<BasketWithWeights>::into_visitor(),
    )?;
    assert!(cursor.is_empty());
    Ok(decoded)
}

#[tokio::test]
async fn baskets_with_weights() -> TestResult {
    let baskets = baskets("baskets_with_weights", 9_088_596).await?;
    let recorded = recorded_baskets_with_weights("baskets_with_weights", 9_088_596).await?;

    let nonempty = recorded.iter().filter(|b| !b.weights.is_empty()).count();
    assert_eq!(nonempty, 21);
    let mut expected: Vec<_> = recorded
        .iter()
        .map(|b| (b.hotkey, b.nav_tao, b.shares))
        .collect();
    expected.sort_by_key(|&(hotkey, ..)| hotkey);
    let skipped: Vec<_> = baskets
        .baskets
        .iter()
        .map(|b| (b.hotkey, b.nav_tao.get(), b.shares))
        .collect();
    assert_eq!(skipped, expected);
    assert!(baskets.baskets.iter().all(|b| b.rate_bits.is_some()));
    insta::assert_debug_snapshot!(baskets);
    Ok(())
}

#[tokio::test]
async fn baskets_head() -> TestResult {
    let baskets = baskets("baskets_head", 9_490_000).await?;
    assert_eq!(baskets.baskets.len(), 191);
    assert!(
        baskets
            .baskets
            .windows(2)
            .all(|w| w[0].hotkey < w[1].hotkey)
    );
    assert!(baskets.baskets.iter().all(|b| b.rate_bits.is_some()));
    insta::assert_debug_snapshot!(baskets);
    Ok(())
}

#[tokio::test]
async fn baskets_before_441() -> TestResult {
    let baskets = baskets("baskets_before_441", 8_636_191).await?;
    assert_eq!(baskets.baskets, []);
    insta::assert_debug_snapshot!(baskets);
    Ok(())
}

/// Runs `Chain::identities` at `block` over the repository's fixture `case`.
async fn identities(case: &str, block: u32) -> Result<Identities, Box<dyn Error>> {
    let chain = chain(&[case])?;
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    Ok(chain.identities(at).await?)
}

#[tokio::test]
async fn identities_before_290() -> TestResult {
    let identities = identities("identities_before_290", 5_947_547).await?;
    assert_eq!(identities.identities, []);
    insta::assert_debug_snapshot!(identities);
    Ok(())
}

#[tokio::test]
async fn identities_before_432() -> TestResult {
    let identities = identities("identities_before_432", 8_636_190).await?;
    assert_eq!(identities.identities.len(), 125);
    assert!(
        identities
            .identities
            .windows(2)
            .all(|w| w[0].netuid < w[1].netuid)
    );
    insta::assert_debug_snapshot!(identities);
    Ok(())
}

#[tokio::test]
async fn identities_head() -> TestResult {
    let identities = identities("identities_head", 9_490_000).await?;
    assert_eq!(identities.identities.len(), 121);
    assert!(
        identities
            .identities
            .windows(2)
            .all(|w| w[0].netuid < w[1].netuid)
    );
    insta::assert_debug_snapshot!(identities);
    Ok(())
}

/// Runs `Chain::validator_inputs` at `block` over the repository's fixture `case`, 3 keys to a
/// page, and checks the order and the joins that every snapshot keeps.
async fn validator_inputs(case: &str, block: u32) -> Result<ValidatorInputs, Box<dyn Error>> {
    let page = NonZeroU32::new(3).ok_or("a page of 0")?;
    let chain = chain(&[case])?.with_page_size(page);
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    let inputs = chain.validator_inputs(at).await?;

    assert!(inputs.delegates.is_sorted_by(|a, b| a.0 < b.0));
    assert!(inputs.alpha.is_sorted_by(|a, b| (a.0, a.1) < (b.0, b.1)));
    assert!(inputs.staking.is_sorted_by(|a, b| a.0 < b.0));
    assert!(
        inputs
            .dividends
            .is_sorted_by(|a, b| (a.0, a.1) < (b.0, b.1))
    );
    assert!(inputs.moving_price_bits.is_sorted_by(|a, b| a.0 < b.0));
    let delegates: Vec<_> = inputs.delegates.iter().map(|d| d.0).collect();
    let owned: Vec<_> = inputs.owners.iter().map(|o| o.0).collect();
    assert_eq!(owned, delegates);
    let owners: BTreeSet<_> = inputs.owners.iter().map(|o| o.1).collect();
    let named: BTreeSet<_> = inputs.names.iter().map(|n| n.0).collect();
    assert_eq!(named, owners);
    Ok(inputs)
}

#[tokio::test]
async fn validators_before_432() -> TestResult {
    insta::assert_debug_snapshot!(validator_inputs("validators_before_432", 8_636_190).await?);
    Ok(())
}

#[tokio::test]
async fn validators_head() -> TestResult {
    insta::assert_debug_snapshot!(validator_inputs("validators_head", 9_490_000).await?);
    Ok(())
}

/// Reads `Delegates` at `block` from the repository's fixture `case`, with the specs of the block
/// and the metadata the read was served.
async fn read_delegates(
    case: &str,
    block: u32,
) -> Result<(SpecAt, Vec<(Hotkey, u16)>, Vec<(BlockNumber, SpecVersion)>), Box<dyn Error>> {
    let chain = chain(&[case])?;
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    let delegates = chain.delegates(at).await?;
    Ok((at.spec, delegates, chain.source().served()))
}

/// How many delegates have each take.
fn take_counts(delegates: &[(Hotkey, u16)]) -> BTreeMap<u16, usize> {
    let mut counts = BTreeMap::new();
    for &(_, take) in delegates {
        *counts.entry(take).or_default() += 1;
    }
    counts
}

fn spec_at(executed_by: u32, state: u32) -> SpecAt {
    SpecAt {
        executed_by: SpecVersion::new(executed_by),
        state: SpecVersion::new(state),
    }
}

#[tokio::test]
async fn delegates_u16_at_424() -> TestResult {
    let (spec, delegates, served) = read_delegates("delegates_u16_at_424", 8_636_190).await?;
    assert_eq!(spec, spec_at(424, 432));
    assert_eq!(
        served,
        [(BlockNumber::new(8_636_189), SpecVersion::new(424))],
        "the upgrade block decodes with the metadata of spec 424, which stores a plain u16"
    );
    assert_eq!(delegates.len(), 400);
    assert!(delegates.is_sorted_by(|a, b| a.0 < b.0));
    insta::assert_debug_snapshot!(take_counts(&delegates));
    Ok(())
}

#[tokio::test]
async fn delegates_at_432_first() -> TestResult {
    let (spec, delegates, served) = read_delegates("delegates_at_432_first", 8_636_191).await?;
    assert_eq!(spec, spec_at(432, 432));
    assert_eq!(
        served,
        [(BlockNumber::new(8_636_190), SpecVersion::new(432))],
        "the first block spec 432 executed decodes with its PerU16"
    );
    assert_eq!(delegates.len(), 400);
    assert!(delegates.is_sorted_by(|a, b| a.0 < b.0));

    let (_, before, _) = read_delegates("delegates_u16_at_424", 8_636_190).await?;
    assert_eq!(delegates, before, "u16 and PerU16 give the same takes");
    insta::assert_debug_snapshot!(take_counts(&delegates));
    Ok(())
}

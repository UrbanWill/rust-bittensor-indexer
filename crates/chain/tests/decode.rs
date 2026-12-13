//! Decodes recorded blocks offline, through `Chain<FixtureSource>`.

use bt_chain::{
    BlockSource, Chain, ChainError, DecodeKind, Decodes, FixtureError, FixtureSource, Gate,
    RpcLimits, RuntimeCall, StoragePage, StorageQuery, Subtensor, VersionTable, stake_added_at,
};
use bt_domain::{
    Alpha, Baskets, BlockNumber, BlockRef, Declared, Epochs, Hotkey, Identities, PriceSource,
    Prices, SpecAt, SpecVersion, Take, ValidatorInputs,
};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use subxt::config::Config;
use subxt::ext::codec::{Decode, Encode};
use subxt::ext::frame_decode::runtime_apis::decode_runtime_api_response;
use subxt::ext::frame_metadata::{RuntimeMetadata, RuntimeMetadataPrefixed};
use subxt::ext::scale_decode::{DecodeAsType, IntoVisitor};
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

/// The upgrade block of spec 490, which spec 488 executed.
const UPGRADE_490: u32 = 9_478_217;

/// The upgrade block of spec 257, which spec 252 executed. Its `StakeAdded` have 5 fields.
const UPGRADE_257: u32 = 5_228_683;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn chain(cases: &[&str]) -> Result<Chain<FixtureSource>, FixtureError> {
    chain_in(&fixtures(), cases)
}

fn chain_in(dir: &Path, cases: &[&str]) -> Result<Chain<FixtureSource>, FixtureError> {
    let source = FixtureSource::load(dir, cases)?;
    Ok(Chain::new(
        source,
        RpcLimits::default(),
        CancellationToken::new(),
    ))
}

async fn prices_in(dir: &Path, case: &str, block: u32) -> Result<Prices, Box<dyn Error>> {
    let chain = chain_in(dir, &[case])?;
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    Ok(chain.prices(at).await?)
}

async fn prices(case: &str, block: u32) -> Result<Prices, Box<dyn Error>> {
    prices_in(&fixtures(), case, block).await
}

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

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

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

struct UpgradeTo257 {
    spec: SpecAt,
    cfg: Subtensor,
    raw_events: Vec<u8>,
}

async fn upgrade_to_257_with_metadata_of(of: Decodes) -> Result<UpgradeTo257, Box<dyn Error>> {
    let chain = chain(&["stake_added_5228683"])?;
    let at = chain.block_ref(BlockNumber::new(UPGRADE_257)).await?;
    let (_, md) = chain.metadata(at, of).await?;
    let cfg = Subtensor::new(Arc::new(RwLock::new(VersionTable::seed()?)));
    cfg.set_metadata_for_spec_version(at.spec.executed_by.get(), md);
    Ok(UpgradeTo257 {
        spec: at.spec,
        cfg,
        raw_events: chain.raw_events(at).await?,
    })
}

#[tokio::test]
async fn parent_metadata_decodes_upgrade_block() -> TestResult {
    let block = upgrade_to_257_with_metadata_of(Decodes::Storage).await?;
    assert_eq!(block.spec, spec_at(252, 257));
    let stakes = stake_added_at(block.cfg, BlockNumber::new(UPGRADE_257), block.raw_events)?;
    assert_eq!(stakes.len(), 4);
    assert!(stakes.iter().all(|s| s.fee.is_none()), "{stakes:?}");
    insta::assert_debug_snapshot!(stakes);
    Ok(())
}

#[tokio::test]
async fn own_metadata_rejects_upgrade_block() -> TestResult {
    let block = upgrade_to_257_with_metadata_of(Decodes::RuntimeApi).await?;
    assert_eq!(block.spec, spec_at(252, 257));
    let err = stake_added_at(block.cfg, BlockNumber::new(UPGRADE_257), block.raw_events)
        .expect_err("spec 257's metadata decoded the events of block 5,228,683");
    assert_eq!(err.kind, DecodeKind::Event);
    assert_eq!(err.item, "StakeAdded");
    Ok(())
}

#[tokio::test]
async fn epochs_pre_261() -> TestResult {
    let epochs = epochs("epochs_pre_261", 4_999_997).await?;
    assert!(!epochs.dividends.is_empty());
    assert!(epochs.dividends.iter().all(|d| d.dividend != Alpha::ZERO));
    assert!(epochs.dividends.iter().all(|d| d.stake_at_epoch.is_none()));
    insta::assert_debug_snapshot!(epochs);
    Ok(())
}

#[tokio::test]
async fn epochs_without_alpha_dividends_declared() -> TestResult {
    const CASE: &str = "epochs_pre_261";
    let dir = fixtures_without(CASE, &[], 244, "AlphaDividendsPerSubnet")?;
    let chain = chain_in(&dir.0, &[CASE])?;
    let at = chain.block_ref(BlockNumber::new(4_999_997)).await?;
    let epochs = chain.epochs(at).await?;
    assert_eq!(epochs.ran_epoch, Declared::Absent);
    assert_eq!(epochs.registrations, Declared::Absent);
    assert_eq!(epochs.dividends, []);
    Ok(())
}

/// Netuid 92 is one subnet at block 8,636,145 and another at block 9,260,479.
#[tokio::test]
async fn epochs_report_a_netuid_registered_again_at_its_new_block() -> TestResult {
    let registered_block_of_92 = |epochs: &Epochs| {
        let registered: Vec<u32> = epochs
            .registrations
            .present()
            .unwrap()
            .iter()
            .filter(|r| r.netuid.get() == 92)
            .map(|r| r.registered_block.get())
            .collect();
        registered
    };

    let before = epochs("epochs_before_432", 8_636_145).await?;
    let after = epochs("epochs_post_261", 9_260_479).await?;

    assert_eq!(before.registrations.present().unwrap().len(), 128);
    assert_eq!(after.registrations.present().unwrap().len(), 128);
    assert_eq!(registered_block_of_92(&before), [8_352_006]);
    assert_eq!(registered_block_of_92(&after), [9_247_819]);
    Ok(())
}

#[tokio::test]
async fn epochs_without_network_registered_at_declared() -> TestResult {
    const CASE: &str = "epochs_post_261";
    let declared = epochs(CASE, 9_260_479).await?;
    let dir = fixtures_without(CASE, &[], 475, "NetworkRegisteredAt")?;
    let chain = chain_in(&dir.0, &[CASE])?;
    let at = chain.block_ref(BlockNumber::new(9_260_479)).await?;

    let epochs = chain.epochs(at).await?;

    assert_eq!(epochs.registrations, Declared::Absent);
    assert_eq!(epochs.dividends, declared.dividends);
    assert_eq!(epochs.dividends.len(), 54);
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
    assert!(epochs.dividends.iter().all(|d| d.dividend != Alpha::ZERO));
    assert!(epochs.dividends.iter().all(|d| d.stake_at_epoch.is_some()));
    insta::assert_debug_snapshot!(epochs);
    Ok(())
}

#[tokio::test]
async fn epochs_post_261() -> TestResult {
    let epochs = epochs("epochs_post_261", 9_260_479).await?;
    assert!(!epochs.dividends.is_empty());
    assert!(epochs.dividends.iter().all(|d| d.dividend != Alpha::ZERO));
    assert!(epochs.dividends.iter().all(|d| d.stake_at_epoch.is_some()));
    insta::assert_debug_snapshot!(epochs);
    Ok(())
}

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
        .present()
        .unwrap()
        .iter()
        .map(|b| (b.hotkey, b.nav_tao.get(), b.shares))
        .collect();
    assert_eq!(skipped, expected);
    assert!(
        baskets
            .baskets
            .present()
            .unwrap()
            .iter()
            .all(|b| b.rate_bits.is_some())
    );
    insta::assert_debug_snapshot!(baskets);
    Ok(())
}

#[tokio::test]
async fn baskets_head() -> TestResult {
    let baskets = baskets("baskets_head", 9_490_000).await?;
    assert_eq!(baskets.baskets.present().unwrap().len(), 191);
    assert!(
        baskets
            .baskets
            .present()
            .unwrap()
            .windows(2)
            .all(|w| w[0].hotkey < w[1].hotkey)
    );
    assert!(
        baskets
            .baskets
            .present()
            .unwrap()
            .iter()
            .all(|b| b.rate_bits.is_some())
    );
    insta::assert_debug_snapshot!(baskets);
    Ok(())
}

#[tokio::test]
async fn baskets_before_441() -> TestResult {
    let baskets = baskets("baskets_before_441", 8_636_191).await?;
    assert_eq!(baskets.baskets, Declared::Absent);
    insta::assert_debug_snapshot!(baskets);
    Ok(())
}

async fn identities(case: &str, block: u32) -> Result<Identities, Box<dyn Error>> {
    let chain = chain(&[case])?;
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    Ok(chain.identities(at).await?)
}

#[tokio::test]
async fn identities_before_290() -> TestResult {
    let identities = identities("identities_before_290", 5_947_547).await?;
    assert_eq!(identities.identities, Declared::Absent);
    insta::assert_debug_snapshot!(identities);
    Ok(())
}

#[tokio::test]
async fn identities_before_432() -> TestResult {
    let identities = identities("identities_before_432", 8_636_190).await?;
    assert_eq!(identities.identities.present().unwrap().len(), 125);
    assert!(
        identities
            .identities
            .present()
            .unwrap()
            .windows(2)
            .all(|w| w[0].netuid < w[1].netuid)
    );
    insta::assert_debug_snapshot!(identities);
    Ok(())
}

#[tokio::test]
async fn identities_head() -> TestResult {
    let identities = identities("identities_head", 9_490_000).await?;
    assert_eq!(identities.identities.present().unwrap().len(), 121);
    assert!(
        identities
            .identities
            .present()
            .unwrap()
            .windows(2)
            .all(|w| w[0].netuid < w[1].netuid)
    );
    insta::assert_debug_snapshot!(identities);
    Ok(())
}

async fn validator_inputs(case: &str, block: u32) -> Result<ValidatorInputs, Box<dyn Error>> {
    let page = NonZeroU32::MIN;
    let chain = chain(&[case])?.with_page_size(page);
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    Ok(chain.validator_inputs(at).await?)
}

fn assert_sorted_and_joined(inputs: &ValidatorInputs) {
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
}

#[tokio::test]
async fn validators_before_432() -> TestResult {
    let inputs = validator_inputs("validators_before_432", 8_636_190).await?;
    assert_sorted_and_joined(&inputs);
    insta::assert_debug_snapshot!(inputs);
    Ok(())
}

#[tokio::test]
async fn validators_head() -> TestResult {
    let inputs = validator_inputs("validators_head", 9_490_000).await?;
    assert_sorted_and_joined(&inputs);
    insta::assert_debug_snapshot!(inputs);
    Ok(())
}

/// The storage key of `SubtensorModule.TaoWeight`.
const TAO_WEIGHT_KEY: &str = "0x658faa385070e074c85bf6b568cf05556b2684762c3b1e22ffb4a92939298741";

fn fixtures_unstored(case: &str, key: &str) -> Result<TempDir, Box<dyn Error>> {
    let dir = TempDir(std::env::temp_dir().join(format!(
        "bt-chain-{case}-unstored-{key}-{}",
        std::process::id()
    )));
    fs::create_dir_all(dir.0.join("state"))?;
    std::os::unix::fs::symlink(fixtures().join("metadata"), dir.0.join("metadata"))?;
    let state = format!("state/{case}.json");
    let mut fixture: serde_json::Value =
        serde_json::from_slice(&fs::read(fixtures().join(&state))?)?;
    let entry = fixture
        .get_mut("storage")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or("the fixture has no storage")?
        .iter_mut()
        .find(|entry| entry.get("key").is_some_and(|k| k == key))
        .ok_or("the fixture does not record the key")?;
    *entry
        .get_mut("value")
        .ok_or("the entry has no value field")? = serde_json::Value::Null;
    fs::write(dir.0.join(&state), serde_json::to_vec(&fixture)?)?;
    Ok(dir)
}

#[tokio::test]
async fn tao_weight_with_no_stored_value_reads_its_metadata_default() -> TestResult {
    const CASE: &str = "validators_head";
    let block = BlockNumber::new(9_490_000);
    let dir = fixtures_unstored(CASE, TAO_WEIGHT_KEY)?;
    let chain = chain_in(&dir.0, &[CASE])?;
    let at = chain.block_ref(block).await?;

    let unstored = chain.validator_inputs(at).await?.tao_weight;

    let stored = validator_inputs(CASE, block.get()).await?.tao_weight;
    assert_eq!(stored, 3_320_413_933_267_719_290);
    assert_eq!(unstored, 971_718_665_099_567_868);
    Ok(())
}

async fn read_delegates(
    case: &str,
    block: u32,
) -> Result<(SpecAt, Vec<(Hotkey, Take)>, Vec<(BlockNumber, SpecVersion)>), Box<dyn Error>> {
    let chain = chain(&[case])?;
    let at = chain.block_ref(BlockNumber::new(block)).await?;
    let delegates = chain.delegates(at).await?;
    Ok((at.spec, delegates, chain.source().served()))
}

fn take_counts(delegates: &[(Hotkey, Take)]) -> BTreeMap<u16, usize> {
    let mut counts = BTreeMap::new();
    for &(_, take) in delegates {
        *counts.entry(take.get()).or_default() += 1;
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

/// A node returns full pages until a map ends. A provider that caps a page below the size the
/// read asks for returns short pages before the end, and a short page does not end the read.
#[tokio::test]
async fn a_source_that_caps_each_page_loses_no_entry_of_a_paged_read() -> TestResult {
    const CASE: &str = "delegates_u16_at_424";
    let (_, whole, _) = read_delegates(CASE, 8_636_190).await?;
    let seven = NonZeroU32::new(7).ok_or("a cap of 0")?;
    let capped = FixtureSource::load(&fixtures(), &[CASE])?.with_page_cap(seven);
    let chain = Chain::new(capped, RpcLimits::default(), CancellationToken::new());
    let at = chain.block_ref(BlockNumber::new(8_636_190)).await?;

    let delegates = chain.delegates(at).await?;

    assert_eq!(delegates.len(), 400);
    assert_eq!(delegates, whole);
    Ok(())
}

/// A source that answers a keyed read with its entries in the reverse of the order asked for.
struct Reversed(FixtureSource);

impl BlockSource for Reversed {
    async fn finalized_head(&self, gate: &Gate) -> Result<BlockRef, ChainError> {
        self.0.finalized_head(gate).await
    }

    async fn block_ref(&self, gate: &Gate, n: BlockNumber) -> Result<BlockRef, ChainError> {
        self.0.block_ref(gate, n).await
    }

    async fn storage(
        &self,
        gate: &Gate,
        at: BlockRef,
        q: StorageQuery,
    ) -> Result<StoragePage, ChainError> {
        let keyed = matches!(q, StorageQuery::Keys(_));
        let mut page = self.0.storage(gate, at, q).await?;
        if keyed {
            page.entries.reverse();
        }
        Ok(page)
    }

    async fn runtime_api(
        &self,
        gate: &Gate,
        at: BlockRef,
        call: RuntimeCall,
    ) -> Result<Vec<u8>, ChainError> {
        self.0.runtime_api(gate, at, call).await
    }

    async fn code_hash(&self, gate: &Gate, n: BlockNumber) -> Result<[u8; 32], ChainError> {
        self.0.code_hash(gate, n).await
    }

    async fn spec(&self, gate: &Gate, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        self.0.spec(gate, n).await
    }
}

fn reversed(case: &str) -> Result<Chain<Reversed>, FixtureError> {
    let source = Reversed(FixtureSource::load(&fixtures(), &[case])?);
    Ok(Chain::new(
        source,
        RpcLimits::default(),
        CancellationToken::new(),
    ))
}

/// A value belongs to the key it came with. Its place in the answer says nothing.
#[tokio::test]
async fn a_keyed_read_answered_in_another_order_decodes_to_the_same_rows() -> TestResult {
    let at = |block: u32| BlockNumber::new(block);

    let chain = reversed("prices_head")?;
    let read = chain.prices(chain.block_ref(at(9_490_000)).await?).await?;
    assert_eq!(read, prices("prices_head", 9_490_000).await?);

    let chain = reversed("epochs_post_261")?;
    let read = chain.epochs(chain.block_ref(at(9_260_479)).await?).await?;
    assert_eq!(read, epochs("epochs_post_261", 9_260_479).await?);

    let chain = reversed("baskets_head")?;
    let read = chain.baskets(chain.block_ref(at(9_490_000)).await?).await?;
    assert_eq!(read, baskets("baskets_head", 9_490_000).await?);

    let chain = reversed("validators_head")?;
    let read = chain
        .validator_inputs(chain.block_ref(at(9_490_000)).await?)
        .await?;
    assert_eq!(read, validator_inputs("validators_head", 9_490_000).await?);
    Ok(())
}

/// Every job that reads a block shares one read of its `NetworksAdded`, so the second job to
/// read the block sends only the requests of its own items.
#[tokio::test]
async fn a_second_job_at_a_block_reads_no_networks_added() -> TestResult {
    let chain = chain(&["prices_head"])?;
    let at = chain.block_ref(BlockNumber::new(9_490_000)).await?;
    let first = chain.for_worker("epochs");
    let second = chain.for_worker("prices");

    let read_first = first.prices(at).await?;
    let read_second = second.prices(at).await?;

    assert_eq!(read_first, read_second);
    assert_eq!(first.calls(), 8);
    assert_eq!(second.calls(), 2);
    Ok(())
}

/// The validator snapshot reads its maps at once, and lists the next page of a map while it
/// fetches the values of the page before. On the recorded block in pages of 1 key, every call
/// taking 100 ms, its 96 calls take 11 round trips, where one after another they took 61, with
/// no more calls in flight than `chain.rpc_max_in_flight`.
#[tokio::test(start_paused = true)]
async fn the_validator_snapshot_overlaps_its_round_trips() -> TestResult {
    const CASE: &str = "validators_head";
    let round_trip = std::time::Duration::from_millis(100);
    let source = FixtureSource::load(&fixtures(), &[CASE])?.with_latency(round_trip..=round_trip);
    let page = NonZeroU32::MIN;
    let chain =
        Chain::new(source, RpcLimits::default(), CancellationToken::new()).with_page_size(page);
    let at = chain.block_ref(BlockNumber::new(9_490_000)).await?;
    chain.metadata(at, Decodes::Storage).await?;
    let calls_before = chain.source().calls();
    let started = tokio::time::Instant::now();

    let inputs = chain.validator_inputs(at).await?;

    let round_trips = started.elapsed().as_millis() / round_trip.as_millis();
    let calls = chain.source().calls() - calls_before;
    assert_eq!(inputs, validator_inputs(CASE, 9_490_000).await?);
    assert_eq!((calls, round_trips), (96, 11));
    assert!(chain.source().max_in_flight() <= 16);
    Ok(())
}

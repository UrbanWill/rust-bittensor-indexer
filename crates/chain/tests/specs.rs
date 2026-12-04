//! Learns the specs a reader needs from a spec table and the chain, offline.

use bt_chain::{BlockSource, Chain, FixtureSource, RpcLimits, Runtimes, VersionTable};
use bt_domain::{BlockNumber, NewRuntime, SpecVersion};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn Error>>;

const CASE: &str = "prices_upgrade_block_9478217";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn stored(spec: u32, first_block: u32) -> Result<NewRuntime, Box<dyn Error>> {
    Ok(NewRuntime {
        spec: SpecVersion::new(spec),
        first_block: BlockNumber::new(first_block),
        metadata: fs::read(fixtures().join(format!("metadata/{spec}.scale")))?,
    })
}

async fn learn_each<S: BlockSource>(
    chain: &Chain<S>,
    table: &VersionTable,
    blocks: impl IntoIterator<Item = u32>,
) -> Result<Vec<NewRuntime>, Box<dyn Error>> {
    let mut learned = Vec::new();
    for n in blocks.into_iter().map(BlockNumber::new) {
        learned.extend(chain.learn_specs(table, n..=n).await?);
    }
    Ok(learned)
}

fn upgrades(learned: &[NewRuntime]) -> Vec<(u32, u32)> {
    learned
        .iter()
        .map(|rt| (rt.spec.get(), rt.first_block.get()))
        .collect()
}

#[tokio::test]
async fn sparse_reader_stores_the_upgrade_block() -> TestResult {
    let chain_specs = VersionTable::parse("spec,first_block\n488,1\n490,1234\n")?;
    let source = FixtureSource::load(&fixtures(), &[CASE])?.with_specs(chain_specs);
    let chain = Chain::new(source, RpcLimits::default(), CancellationToken::new())
        .with_runtimes(Runtimes::load(vec![stored(488, 1)?])?);
    let table = VersionTable::parse("spec,first_block\n488,1\n")?;

    let learned = learn_each(&chain, &table, [1_000, 1_500]).await?;

    assert_eq!(upgrades(&learned), [(490, 1_234)]);
    assert_eq!(learned[0], stored(490, 1_234)?);
    Ok(())
}

#[tokio::test]
async fn a_spec_with_cached_metadata_that_the_table_lacks_is_still_learned() -> TestResult {
    let chain_specs = VersionTable::parse("spec,first_block\n488,1\n490,1234\n")?;
    let source = FixtureSource::load(&fixtures(), &[CASE])?.with_specs(chain_specs);
    let cached = Runtimes::load(vec![stored(488, 1)?, stored(490, 1_234)?])?;
    let chain =
        Chain::new(source, RpcLimits::default(), CancellationToken::new()).with_runtimes(cached);
    let table = VersionTable::parse("spec,first_block\n488,1\n")?;

    let learned = learn_each(&chain, &table, [1_500]).await?;

    assert_eq!(learned, [stored(490, 1_234)?]);
    Ok(())
}

#[tokio::test]
async fn sparse_reader_finds_490_missing_from_the_table() -> TestResult {
    let file = fs::read_to_string(fixtures().join("specs.csv"))?;
    let before_490: String = file
        .lines()
        .take_while(|line| !line.starts_with("490,"))
        .map(|line| format!("{line}\n"))
        .collect();
    let mut table = VersionTable::parse(&before_490)?;
    assert_eq!(
        table.rows().last(),
        Some((BlockNumber::new(9_442_681), SpecVersion::new(488)))
    );
    let source = FixtureSource::load(&fixtures(), &[CASE])?.with_specs(VersionTable::seed()?);
    let chain = Chain::new(source, RpcLimits::default(), CancellationToken::new());

    let learned = learn_each(&chain, &table, (9_478_000..=9_478_300).step_by(100)).await?;

    assert_eq!(upgrades(&learned), [(488, 9_442_681), (490, 9_478_217)]);
    assert_eq!(
        chain.source().served(),
        [
            (BlockNumber::new(9_442_681), SpecVersion::new(488)),
            (BlockNumber::new(9_478_217), SpecVersion::new(490)),
        ],
        "each spec's metadata is fetched once"
    );
    let new = &learned[1];
    table.add(new.spec, new.first_block)?;
    let at = table.spec_at(BlockNumber::new(9_478_218));
    assert_eq!(at.map(|at| at.executed_by), Some(SpecVersion::new(490)));
    Ok(())
}

use crate::config;
use bt_chain::{FixtureSource, VersionTable};
use bt_domain::{BlockNumber, SpecVersion};
use std::fs;
use std::path::Path;

const CASES: [&str; 3] = [
    "prices_head_9490001",
    "prices_head_9490002",
    "prices_head_9490003",
];

pub(crate) fn ingest_config(database_url: &str, vars: &[(&str, &str)]) -> config::Ingest {
    let mut loaded = None;
    figment::Jail::expect_with(|jail| {
        jail.clear_env();
        jail.set_env("BT_CHAIN__URLS", "wss://node.invalid/s3cr3t");
        jail.set_env("BT_DATABASE__URL", database_url);
        for (name, value) in vars {
            jail.set_env(name, value);
        }
        loaded = Some(config::load::<config::Ingest>().map_err(|err| *err)?);
        Ok(())
    });
    loaded.unwrap()
}

pub(crate) const HEAD: u32 = 9_490_003;
const HEAD_MS: u64 = 1_794_483_780_000;

pub(crate) fn recorded() -> FixtureSource {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let metadata = |spec: u32| fs::read(fixtures.join(format!("metadata/{spec}.scale"))).unwrap();
    let ms_at = |n: BlockNumber| HEAD_MS - 12_000 * u64::from(HEAD - n.get());
    FixtureSource::load(&fixtures, &CASES)
        .unwrap()
        .with_specs(VersionTable::seed().unwrap())
        .with_metadata(SpecVersion::new(488), metadata(488))
        .with_metadata(SpecVersion::new(475), metadata(475))
        .with_clock(ms_at)
}

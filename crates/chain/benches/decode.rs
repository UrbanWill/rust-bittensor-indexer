#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Decodes one recorded `TotalHotkeyAlpha` page.

use bt_chain::{Chain, Decodes, FixtureSource, RpcLimits, StorageQuery, decode_total_hotkey_alpha};
use bt_domain::BlockNumber;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;
use std::path::Path;
use subxt::ext::frame_decode::storage::encode_storage_key;
use tokio_util::sync::CancellationToken;

const CASE: &str = "validators_head";
const BLOCK: u32 = 9_490_000;

fn total_hotkey_alpha_page(c: &mut Criterion) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let source = FixtureSource::load(&fixtures, &[CASE]).unwrap();
    let chain = Chain::new(source, RpcLimits::default(), CancellationToken::new());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (at, md, page) = runtime.block_on(async {
        let at = chain.block_ref(BlockNumber::new(BLOCK)).await.unwrap();
        let (_, md) = chain.metadata(at, Decodes::Storage).await.unwrap();
        let prefix =
            encode_storage_key("SubtensorModule", "TotalHotkeyAlpha", (), &*md, md.types())
                .unwrap();
        let query = StorageQuery::Prefix {
            prefix,
            start: None,
            page: 1000,
        };
        let keys = chain.storage(at, query).await.unwrap().entries;
        let keys = keys.into_iter().map(|(key, _)| key).collect();
        let page = chain.storage(at, StorageQuery::Keys(keys)).await.unwrap();
        (at, md, page)
    });
    let entries: Vec<(Vec<u8>, Vec<u8>)> = page
        .entries
        .into_iter()
        .map(|(key, value)| (key, value.unwrap()))
        .collect();
    let decoded = decode_total_hotkey_alpha(&md, at, &entries).unwrap();
    assert_eq!(decoded.len(), entries.len());
    assert!(!decoded.is_empty(), "the recorded page is empty");

    let mut group = c.benchmark_group("decode");
    group.throughput(Throughput::Elements(u64::try_from(entries.len()).unwrap()));
    group.bench_function("total_hotkey_alpha_page", |b| {
        b.iter(|| decode_total_hotkey_alpha(black_box(&md), at, black_box(&entries)).unwrap());
    });
    group.finish();
}

criterion_group!(benches, total_hotkey_alpha_page);
criterion_main!(benches);

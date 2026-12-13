//! `metadata diff`: list each spec where an item we read or decode changed type.

use crate::config::Node;
use crate::node;
use anyhow::{Context, anyhow, bail};
use bt_chain::{Chain, EVENTS, READS, SubxtSource, VersionTable, changes, decode_metadata};
use bt_domain::{BlockNumber, SpecVersion};
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use tokio::sync::OnceCell;

const CACHE: &str = ".cache/metadata";

/// Prints, as a Markdown table, each item of `READS` and `EVENTS` whose shape differs between
/// consecutive rows of `fixtures/specs.csv`. It uses `node` only for a spec whose metadata is not
/// in the cache yet, so an error that loading it gave is reported only then.
pub(crate) async fn diff(node: &Result<Node, Box<figment::Error>>) -> anyhow::Result<()> {
    let chain = OnceCell::new();
    let mut specs = Vec::new();
    for (first_block, spec) in VersionTable::seed()?.rows() {
        let bytes = metadata_bytes(&chain, node, first_block, spec).await?;
        let md = decode_metadata(&bytes)
            .with_context(|| format!("decoding the metadata of spec {spec}"))?;
        specs.push((spec, md));
    }
    let items: Vec<_> = READS.iter().chain(EVENTS).copied().collect();

    let mut out = io::stdout().lock();
    writeln!(out, "# Shape changes since spec 219\n")?;
    writeln!(
        out,
        "Each spec in `fixtures/specs.csv` where an item we read or decode changed from the spec \
         before it: a type, compared by field names and primitive types, a storage entry's \
         default value, or an event's `pallet/variant` index. `cargo run -p bt-indexer -- metadata diff > docs/shape-changes.md` writes this file.\n"
    )?;
    writeln!(out, "| spec | item | change |")?;
    writeln!(out, "|---|---|---|")?;
    for pair in specs.windows(2) {
        let [(_, old), (spec, new)] = pair else {
            continue;
        };
        for (item, change) in changes(old, new, &items) {
            let change = change.to_string().replace('|', "\\|");
            writeln!(out, "| {spec} | `{item}` | {change} |")?;
        }
    }
    Ok(())
}

async fn metadata_bytes(
    chain: &OnceCell<Chain<SubxtSource>>,
    node: &Result<Node, Box<figment::Error>>,
    first_block: BlockNumber,
    spec: SpecVersion,
) -> anyhow::Result<Vec<u8>> {
    let path = Path::new(CACHE).join(format!("{spec}.scale"));
    match fs::read(&path) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let chain = chain
                .get_or_try_init(|| async {
                    let node = node.as_ref().map_err(|err| {
                        anyhow!("the metadata of spec {spec} is not in {CACHE}, and {err}")
                    })?;
                    anyhow::Ok(node::chain(&node.chain).await?)
                })
                .await?;
            let at = chain.block_ref(first_block).await?;
            if at.spec.state != spec {
                bail!(
                    "block {first_block} reports spec {}, and fixtures/specs.csv says {spec}",
                    at.spec.state
                );
            }
            let bytes = chain.metadata_bytes(at).await?;
            write_atomically(&path, &bytes)?;
            eprintln!("fetched the metadata of spec {spec} at block {first_block}");
            Ok(bytes)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    let dir = Path::new(CACHE);
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

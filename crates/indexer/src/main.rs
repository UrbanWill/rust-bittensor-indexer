//! The `bt-indexer` binary.

mod status;

use bt_chain::{BlockSource, Chain, Decodes, Item, declares};
use bt_domain::{BlockNumber, BlockRef};
use bt_ingest::{PricesJob, run_live, track_head};
use bt_store::{PoolSettings, Store};
use clap::{Parser, Subcommand};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

const WATCH_EVERY: Duration = Duration::from_secs(2);

/// Indexes the Bittensor chain.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Inspect the chain.
    Chain {
        #[command(subcommand)]
        cmd: ChainCmd,
    },
    /// Apply the database migrations.
    Migrate {
        /// The database URL.
        #[arg(long, env = "BT_DATABASE__URL")]
        database_url: String,
    },
    /// Follow the finalized head and index prices until interrupted.
    Ingest {
        /// The archive node's WebSocket URL.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: String,
        /// The database URL.
        #[arg(long, env = "BT_DATABASE__URL")]
        database_url: String,
    },
    /// Show where each job is, from the database alone.
    Status {
        /// The database URL.
        #[arg(long, env = "BT_DATABASE__URL")]
        database_url: String,
        /// Print the table again every 2 seconds until Ctrl-C.
        #[arg(long)]
        watch: bool,
    },
}

#[derive(Subcommand)]
enum ChainCmd {
    /// Print the spec that executed a block and the spec of its state.
    Spec {
        /// The archive node's WebSocket URL.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: String,
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
    /// Print the runtime API metadata's spec and whether it declares two items.
    Metadata {
        /// The archive node's WebSocket URL.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: String,
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
    /// Print a block's specs and its timestamp, with the spec whose metadata decoded it.
    Read {
        /// The archive node's WebSocket URL.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: String,
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
        /// The bound on each node call, in milliseconds.
        #[arg(long, default_value_t = 90_000)]
        rpc_timeout_ms: u64,
    },
    /// Print every subnet's price and reserves at a block.
    Prices {
        /// The archive node's WebSocket URL.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: String,
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
}

/// Reads block `block`, or the finalized head when `block` is `None`.
async fn block_at<S: BlockSource>(
    chain: &Chain<S>,
    block: Option<BlockNumber>,
) -> anyhow::Result<BlockRef> {
    let at = match block {
        Some(n) => chain.block_ref(n).await?,
        None => chain.finalized_head().await?,
    };

    Ok(at)
}

/// Tracks the head and indexes prices until a node or database call fails, or the process gets
/// Ctrl-C.
async fn ingest(url: &str, database_url: &str) -> anyhow::Result<()> {
    let store = Store::connect(database_url, PoolSettings::ingest()).await?;
    store.check_version().await?;
    let chain = Arc::new(Chain::connect(url).await?);
    let (tx, rx) = watch::channel(None);
    tokio::select! {
        tracked = track_head(Arc::clone(&chain), store.clone(), tx) => tracked?,
        indexed = run_live(PricesJob, chain, store, rx) => indexed?,
        interrupted = tokio::signal::ctrl_c() => interrupted?,
    }

    Ok(())
}

/// Reads the head and the checkpoints and renders the table.
async fn status_table(store: &Store) -> anyhow::Result<String> {
    let head = store.chain_head().await?;
    let checkpoints = store.checkpoints().await?;

    Ok(status::render(&checkpoints, head, chrono::Utc::now()))
}

/// Prints the table once, or with `watch` every `WATCH_EVERY` until Ctrl-C.
async fn status(database_url: &str, watch: bool) -> anyhow::Result<()> {
    let store = Store::connect(database_url, PoolSettings::ingest()).await?;
    if !watch {
        println!("{}", status_table(&store).await?);
        return Ok(());
    }

    let mut ticks = tokio::time::interval(WATCH_EVERY);
    let mut interrupted = pin!(tokio::signal::ctrl_c());
    let mut first = true;
    loop {
        tokio::select! {
            _ = ticks.tick() => {
                if !first {
                    println!();
                }
                first = false;
                println!("{}", status_table(&store).await?);
            }
            result = &mut interrupted => return Ok(result?),
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().cmd {
        Cmd::Chain {
            cmd: ChainCmd::Spec { url, block },
        } => {
            let chain = Chain::connect(&url).await?;
            let s = block_at(&chain, block).await?;
            println!(
                "block={} hash={:?} executed_by={} state={}",
                s.number, s.hash, s.spec.executed_by, s.spec.state
            );
        }
        Cmd::Chain {
            cmd: ChainCmd::Metadata { url, block },
        } => {
            let chain = Chain::connect(&url).await?;
            let at = block_at(&chain, block).await?;
            let (spec, md) = chain.metadata(at, Decodes::RuntimeApi).await?;
            let yn = |b: bool| if b { "yes" } else { "no" };
            println!(
                "spec={spec} SubtensorModule.SubnetTAO={} SwapRuntimeApi.current_alpha_price_all={}",
                yn(declares(&md, Item::Storage("SubtensorModule", "SubnetTAO"))),
                yn(declares(
                    &md,
                    Item::Api("SwapRuntimeApi", "current_alpha_price_all")
                )),
            );
        }
        Cmd::Chain {
            cmd:
                ChainCmd::Read {
                    url,
                    block,
                    rpc_timeout_ms,
                },
        } => {
            let chain = Chain::connect(&url)
                .await?
                .with_rpc_timeout(Duration::from_millis(rpc_timeout_ms));
            let at = block_at(&chain, block).await?;
            let (ts, spec) = chain.timestamp(at).await?;
            println!(
                "executed_by={} state={} decoded_with={spec} ts={ts}",
                at.spec.executed_by, at.spec.state
            )
        }
        Cmd::Chain {
            cmd: ChainCmd::Prices { url, block },
        } => {
            let chain = Chain::connect(&url).await?;
            let at = block_at(&chain, block).await?;
            let prices = chain.prices(at).await?;
            println!(
                "spec={} source={:?} subnets={}",
                at.spec.state,
                prices.source,
                prices.points.len()
            );
            for p in &prices.points {
                println!(
                    "netuid={} price={} tao_reserve={} alpha_reserve={}",
                    p.netuid, p.price, p.tao_reserve, p.alpha_reserve
                );
            }
        }
        Cmd::Migrate { database_url } => {
            let report = Store::migrate(&database_url).await?;
            if report.applied.is_empty() {
                println!("database is up to date");
            }
            for name in &report.applied {
                println!("applied {name}");
            }
        }
        Cmd::Ingest { url, database_url } => ingest(&url, &database_url).await?,
        Cmd::Status {
            database_url,
            watch,
        } => status(&database_url, watch).await?,
    }
    Ok(())
}

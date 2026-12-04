//! The `bt-indexer` binary.

mod fixture;
mod metadata;
mod node;
mod specs;
mod status;
mod validators;

use anyhow::Context;
use bt_api::{ApiConfig, AppState};
use bt_chain::{BlockSource, Chain, Decodes, Item, RpcLimits, declares};
use bt_domain::{BlockNumber, BlockRef, Mode};
use bt_ingest::{
    BatchSettings, DEFAULT_CHANNEL_CAPACITY, DEFAULT_CONCURRENCY, DEFAULT_SHUTDOWN_TIMEOUT, Job,
    PricesJob, ReadPlan, RunnerDeps, Supervisor, learn_specs, load_specs, next_block,
};
use bt_store::{PoolSettings, Store};
use bt_telemetry::TelemetryConfig;
use clap::{Parser, Subcommand};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const SERVE_METRICS_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 9101);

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
    /// Record test fixtures.
    Fixture {
        #[command(subcommand)]
        cmd: FixtureCmd,
    },
    /// Compare runtime metadata between specs.
    Metadata {
        #[command(subcommand)]
        cmd: MetadataCmd,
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
    /// Serve the HTTP API until interrupted.
    Serve {
        /// The database URL.
        #[arg(long, env = "BT_DATABASE__URL")]
        database_url: String,
        /// The address the API listens on.
        #[arg(long, env = "BT_API__LISTEN_ADDR", default_value_t = ApiConfig::default().listen_addr)]
        listen_addr: SocketAddr,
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
        /// The bound on each node call, in milliseconds. Omit it to use the default.
        #[arg(long)]
        rpc_timeout_ms: Option<u64>,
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
    /// Print `spec,first_block` for the spec at a block and every runtime upgrade after it.
    Specs {
        /// The archive node's WebSocket URL.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: String,
        /// The block to start from. It gives the first row.
        #[arg(long)]
        from: BlockNumber,
    },
    /// Read every input of the validator snapshot at a block, and print its delegates, key pages,
    /// node requests, and seconds.
    Validators {
        /// The archive node's WebSocket URL.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: String,
        /// The block number.
        #[arg(long)]
        block: BlockNumber,
    },
}

#[derive(Subcommand)]
enum MetadataCmd {
    /// Print, as Markdown, each spec in `fixtures/specs.csv` where an item we read or decode
    /// changed type. Caches each spec's metadata in `.cache/metadata`.
    Diff {
        /// The archive node's WebSocket URL. Needed only for a spec that is not cached yet.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: Option<String>,
    },
}

#[derive(Subcommand)]
enum FixtureCmd {
    /// Run one `Chain` read at a block and save the bytes it fetched as `fixtures/state/<case>.json`.
    Record {
        /// The archive node's WebSocket URL.
        #[arg(long, env = "BT_CHAIN__URLS")]
        url: String,
        /// The block number.
        #[arg(long)]
        block: BlockNumber,
        /// The test case, which names the file.
        #[arg(long)]
        case: String,
        /// The read to run.
        #[arg(long, value_enum)]
        read: fixture::Read,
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

async fn ingest(url: &str, database_url: &str) -> anyhow::Result<()> {
    let token = CancellationToken::new();
    until_signalled(token.clone(), run_ingest(url, database_url, token)).await
}

async fn run_ingest(url: &str, database_url: &str, token: CancellationToken) -> anyhow::Result<()> {
    let _telemetry = bt_telemetry::init(&TelemetryConfig::default())?;
    let Some(started) = unless_cancelled(&token, start_ingest(url, database_url, &token)).await
    else {
        return Ok(());
    };
    started?.run(DEFAULT_SHUTDOWN_TIMEOUT).await?;

    Ok(())
}

async fn start_ingest(
    url: &str,
    database_url: &str,
    token: &CancellationToken,
) -> anyhow::Result<Supervisor> {
    let store = Store::connect(database_url, PoolSettings::ingest()).await?;
    store.check_version().await?;
    let (table, runtimes) = load_specs(&store).await?;
    let table = Arc::new(RwLock::new(table));
    let limits = RpcLimits::default();
    let retry = limits.retry.clone();
    let source = node::source(url, limits.timeout)
        .await?
        .with_specs(Arc::clone(&table));
    let chain = Chain::new(source, limits, token.clone()).with_runtimes(runtimes);
    let tracker = Arc::new(chain.for_worker("head"));
    let prices = Arc::new(chain.for_worker(PricesJob::NAME));

    let head = tracker.finalized_head().await?.number;
    let next = next_block::<PricesJob>(&store, Mode::Live, head).await?;
    learn_specs(&tracker, &store, &table, next..=head).await?;
    let plan = ReadPlan {
        next,
        until: None,
        concurrency: DEFAULT_CONCURRENCY,
    };

    let mut supervisor = Supervisor::new(token.clone());
    let (tx, head) = watch::channel(None);
    supervisor.spawn_head(tracker, store.clone(), table, tx);
    let deps = RunnerDeps {
        chain: prices,
        store,
        head,
    };
    supervisor.spawn_job(
        PricesJob,
        deps,
        plan,
        BatchSettings::LIVE,
        DEFAULT_CHANNEL_CAPACITY,
        retry,
    );

    Ok(supervisor)
}

async fn serve(database_url: &str, listen_addr: SocketAddr) -> anyhow::Result<()> {
    let token = CancellationToken::new();
    until_signalled(token.clone(), run_serve(database_url, listen_addr, token)).await
}

async fn run_serve(
    database_url: &str,
    listen_addr: SocketAddr,
    token: CancellationToken,
) -> anyhow::Result<()> {
    let config = ApiConfig {
        listen_addr,
        ..ApiConfig::default()
    };
    let listener = TcpListener::bind(config.listen_addr)
        .await
        .with_context(|| format!("cannot listen on {}", config.listen_addr))?;
    let telemetry = TelemetryConfig {
        metrics_addr: SERVE_METRICS_ADDR,
        ..TelemetryConfig::default()
    };
    let _telemetry = bt_telemetry::init(&telemetry)?;
    let connecting = async {
        let pool = PoolSettings::api(config.db_max_connections);
        let store = Store::connect(database_url, pool).await?;
        store.check_version().await?;
        anyhow::Ok(store)
    };
    let Some(store) = unless_cancelled(&token, connecting).await else {
        return Ok(());
    };

    let app = bt_api::router(AppState::new(store?));
    tracing::info!(addr = %listen_addr, "serving the API");
    axum::serve(listener, app)
        .with_graceful_shutdown(token.cancelled_owned())
        .await?;

    Ok(())
}

/// Runs `running` to its end, or until SIGTERM or SIGINT. On a signal it cancels `token` and
/// waits for `running`, which must stop on that cancel.
///
/// The handlers are installed before `running` is first polled, so a signal during its start
/// stops it too.
async fn until_signalled(
    token: CancellationToken,
    running: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let mut terminated = signal(SignalKind::terminate())?;
    let mut interrupted = signal(SignalKind::interrupt())?;
    tokio::pin!(running);
    tokio::select! {
        ended = &mut running => return ended,
        _ = terminated.recv() => {}
        _ = interrupted.recv() => {}
    }
    tracing::info!("stopping on a signal");
    token.cancel();
    running.await?;
    tracing::info!("stopped");

    Ok(())
}

/// Runs a step of a start, and returns `None` when `token` is cancelled first. The cancel wins
/// over a step that ends in the same poll, so an error that the cancel caused is not reported.
async fn unless_cancelled<T>(
    token: &CancellationToken,
    step: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = token.cancelled() => None,
        done = step => Some(done),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse().cmd).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err:?}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Chain {
            cmd: ChainCmd::Spec { url, block },
        } => {
            let chain = node::chain(&url).await?;
            let s = block_at(&chain, block).await?;
            println!(
                "block={} hash={:?} executed_by={} state={}",
                s.number, s.hash, s.spec.executed_by, s.spec.state
            );
        }
        Cmd::Chain {
            cmd: ChainCmd::Metadata { url, block },
        } => {
            let chain = node::chain(&url).await?;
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
            let mut limits = RpcLimits::default();
            let node = node::source(&url, limits.timeout).await?;
            if let Some(ms) = rpc_timeout_ms {
                limits.timeout = Duration::from_millis(ms);
            }
            let chain = Chain::new(node, limits, CancellationToken::new());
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
            let chain = node::chain(&url).await?;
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
        Cmd::Chain {
            cmd: ChainCmd::Specs { url, from },
        } => specs::run(&node::chain(&url).await?, from).await?,
        Cmd::Chain {
            cmd: ChainCmd::Validators { url, block },
        } => validators::run(&url, block).await?,
        Cmd::Fixture {
            cmd:
                FixtureCmd::Record {
                    url,
                    block,
                    case,
                    read,
                },
        } => fixture::record(&url, block, &case, read).await?,
        Cmd::Metadata {
            cmd: MetadataCmd::Diff { url },
        } => metadata::diff(url.as_deref()).await?,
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
        Cmd::Serve {
            database_url,
            listen_addr,
        } => serve(&database_url, listen_addr).await?,
        Cmd::Status {
            database_url,
            watch,
        } => status::run(&database_url, watch).await?,
    }
    Ok(())
}

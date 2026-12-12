//! The `bt-indexer` binary.

mod config;
mod fixture;
mod metadata;
mod node;
mod specs;
mod status;
mod validators;

#[cfg(test)]
mod start_test;

use anyhow::Context;
use bt_api::AppState;
use bt_chain::{BlockSource, Chain, Decodes, Item, RetryPolicy, VersionTable, declares};
use bt_domain::{BlockNumber, BlockRef, BlockState, next_range, retention_covers};
use bt_ingest::{
    BasketsJob, EpochsJob, GAP_CHECK_INTERVAL, HEAD_POLL_INTERVAL, IdentitiesJob, Job, JobModes,
    ReadPlan, RunnerDeps, Supervisor, ValidatorsJob, basket_floor, load_specs, open_checkpoint,
};
use bt_store::{IngestLock, PoolSettings, Store};
use clap::{Parser, Subcommand};
use humantime_serde::re::humantime;
use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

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
    Migrate,
    /// Follow the finalized head and run every job until interrupted.
    Ingest,
    /// Print the OpenAPI document of the HTTP API.
    Openapi,
    /// Serve the HTTP API until interrupted.
    Serve,
    /// Show where each job is, from the database alone.
    Status {
        /// Print the table again every 2 seconds until Ctrl-C.
        #[arg(long)]
        watch: bool,
    },
}

#[derive(Subcommand)]
enum ChainCmd {
    /// Print the spec that executed a block and the spec of its state.
    Spec {
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
    /// Print the runtime API metadata's spec and whether it declares two items.
    Metadata {
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
    /// Print a block's specs and its timestamp, with the spec whose metadata decoded it.
    Read {
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
        /// The bound on each node call, in milliseconds. Omit it to use the default.
        #[arg(long)]
        rpc_timeout_ms: Option<u64>,
    },
    /// Print every subnet's price and reserves at a block.
    Prices {
        /// The block number. Omit it to use the finalized head.
        #[arg(long)]
        block: Option<BlockNumber>,
    },
    /// Print `spec,first_block` for the spec at a block and every runtime upgrade after it.
    Specs {
        /// The block to start from. It gives the first row.
        #[arg(long)]
        from: BlockNumber,
    },
    /// Read every input of the validator snapshot at a block, and print its delegates, key pages,
    /// node requests, and seconds.
    Validators {
        /// The block number.
        #[arg(long)]
        block: BlockNumber,
        /// Print `hotkey global_weighted_stake` for the 20 largest validators instead, recomputed
        /// from the block's storage. The counts go to stderr.
        #[arg(long)]
        stake: bool,
    },
}

#[derive(Subcommand)]
enum MetadataCmd {
    /// Print, as Markdown, each spec in `fixtures/specs.csv` where an item we read or decode
    /// changed type. Caches each spec's metadata in `.cache/metadata`.
    Diff,
}

#[derive(Subcommand)]
enum FixtureCmd {
    /// Run one `Chain` read at a block and save the bytes it fetched as `fixtures/state/<case>.json`.
    Record {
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

/// Runs `ingest` until a signal or a failure. Its error is logged before the logs stop, so the
/// error is `Ok(ExitCode::FAILURE)`, and only an error before the logs start is an `Err`.
async fn ingest(config: config::Ingest) -> anyhow::Result<ExitCode> {
    let _telemetry = bt_telemetry::init(&config.telemetry)?;
    log_start("ingest", &config);
    let token = CancellationToken::new();
    let ended = until_signalled(token.clone(), run_ingest(config, token)).await;

    Ok(logged("ingest", ended))
}

/// Logs the one line of a command's start, with the crate version and the settings. The
/// settings' `Debug` output shows no secret, because the node URL and the database URL are
/// `SecretString`s.
fn log_start(command: &str, settings: &impl std::fmt::Debug) {
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        command,
        settings = ?settings,
        "{command} starting"
    );
}

/// Logs the error that ended `command` at `error`, with its chain, and returns the exit code.
fn logged(command: &str, ended: anyhow::Result<()>) -> ExitCode {
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(
                command,
                error = format!("{err:#}"),
                "{command} stopped on an error"
            );
            ExitCode::FAILURE
        }
    }
}

async fn run_ingest(config: config::Ingest, token: CancellationToken) -> anyhow::Result<()> {
    let rpc_timeout = config.chain.limits().timeout;
    let connect_node = async |table| {
        let source = node::source(&config.chain, rpc_timeout).await?;
        anyhow::Ok(source.with_specs(table))
    };
    let starting = start_ingest(&config, &token, connect_node);
    let Some(started) = unless_cancelled(&token, starting).await else {
        return Ok(());
    };
    // The lock lasts until the last commit of the run has ended.
    let (_lock, supervisor) = started?;
    supervisor.run(config.shutdown_timeout).await?;

    Ok(())
}

/// Takes the ingest lock, checks the database, connects to the node with `connect_node`, and
/// starts the head tracker and then every job. Logs one `info` line per step, and one per job.
/// `connect_node` gets the spec table, which the source reads the specs of a block from.
async fn start_ingest<S: BlockSource>(
    config: &config::Ingest,
    token: &CancellationToken,
    connect_node: impl AsyncFnOnce(Arc<RwLock<VersionTable>>) -> anyhow::Result<S>,
) -> anyhow::Result<(IngestLock, Supervisor)> {
    let url = config.database.exposed_url();
    let lock = IngestLock::acquire(url).await?;
    tracing::info!("took the ingest lock");
    let store = Store::connect(url, config.ingest.pool()).await?;
    store.check_version().await?;
    tracing::info!("connected to the database, whose schema version matches");
    tokio::spawn(report_pools(vec![("ingest", store.clone())], token.clone()));
    let prices = config.jobs.prices();
    if let Some(kept) = store.price_retention().await? {
        anyhow::ensure!(
            retention_covers(prices.history(), Some(kept)),
            "jobs.prices.history asks for more history than subnet_price keeps. Its retention \
             policy drops rows older than {}. Change the policy in a migration first.",
            humantime::format_duration(kept),
        );
    }
    let (table, runtimes) = load_specs(&store).await?;
    let (runtimes, fetched_metadata) = runtimes.report_fetched();
    let baskets_floor = basket_floor(&table);
    let table = Arc::new(RwLock::new(table));
    let source = connect_node(Arc::clone(&table)).await?;
    tracing::info!("connected to the node");
    let limits = config.chain.limits();
    let node_retry_for = limits.retry.give_up_after;
    let chain = Chain::new(source, limits, token.clone()).with_runtimes(runtimes);
    let tracker = Arc::new(chain.for_worker("head"));
    let head = tracker.finalized_head().await?;
    tracing::info!(
        block = head.number.get(),
        spec = head.spec.state.get(),
        "read the finalized head"
    );

    // The tracker starts first, so the head's row and metric appear before any job's setup.
    let mut supervisor = Supervisor::new(token.clone());
    let (tx, heads) = watch::channel(None);
    supervisor.spawn_head(
        tracker,
        store.clone(),
        Arc::clone(&table),
        tx,
        HEAD_POLL_INTERVAL,
        node_retry_for,
    );
    supervisor.spawn_gap_check(store.clone(), GAP_CHECK_INTERVAL);
    supervisor.spawn_metadata_store(fetched_metadata, store.clone());

    let jobs = JobStarter {
        head: head.number,
        store,
        table,
        chain,
        heads,
        channel_capacity: config.ingest.channel_capacity(),
        commit_retry: config.ingest.commit_retry(),
    };
    let modes = config.ingest.modes();
    let basket_modes = modes.capped(config.jobs.basket_reads());
    jobs.start(&mut supervisor, prices, modes, None).await?;
    jobs.start(&mut supervisor, ValidatorsJob, modes, None)
        .await?;
    jobs.start(&mut supervisor, EpochsJob, modes, None).await?;
    jobs.start(&mut supervisor, BasketsJob, basket_modes, baskets_floor)
        .await?;
    jobs.start(&mut supervisor, IdentitiesJob, modes, None)
        .await?;

    Ok((lock, supervisor))
}

struct JobStarter<S: BlockSource> {
    head: BlockNumber,
    store: Store,
    table: Arc<RwLock<VersionTable>>,
    chain: Chain<S>,
    heads: watch::Receiver<Option<BlockState>>,
    channel_capacity: NonZeroUsize,
    commit_retry: RetryPolicy,
}

impl<S: BlockSource> JobStarter<S> {
    async fn start<J: Job>(
        &self,
        supervisor: &mut Supervisor,
        job: J,
        modes: JobModes,
        spec_floor: Option<BlockNumber>,
    ) -> anyhow::Result<()> {
        let from = open_checkpoint(&self.store, &job, self.head, spec_floor).await?;
        // The head tracker completes the table up to each head before it publishes it. Nothing
        // completes it downwards, so a job that goes on below the first row cannot run.
        if let Some(range) = next_range(&from, job.history(), job.schedule(), self.head) {
            let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
            anyhow::ensure!(
                table.spec_at(*range.start()).is_some(),
                "the spec table has no row before block {}, where {} goes on",
                range.start(),
                J::NAME,
            );
        }
        let deps = RunnerDeps {
            chain: Arc::new(self.chain.for_worker(J::NAME)),
            store: self.store.clone(),
            head: self.heads.clone(),
        };
        tracing::info!(
            worker = J::NAME,
            interval_blocks = job.schedule().interval(),
            history = ?job.history(),
            start_block = from.start_block.get(),
            last_block = from.last_block.get(),
            mode = %from.mode,
            "started a job"
        );
        let plan = ReadPlan { from, until: None };
        supervisor.spawn_job(
            job,
            deps,
            plan,
            modes,
            self.channel_capacity,
            self.commit_retry.clone(),
        );

        Ok(())
    }
}

/// Runs `serve` until a signal or a failure, and logs its error as `ingest` does.
async fn serve(config: config::Serve) -> anyhow::Result<ExitCode> {
    let listen_addr = config.api.listen_addr;
    let listener = TcpListener::bind(listen_addr)
        .await
        .with_context(|| format!("cannot listen on {listen_addr}"))?;
    let _telemetry = bt_telemetry::init(&config.telemetry)?;
    log_start("serve", &config);
    let token = CancellationToken::new();
    let ended = until_signalled(token.clone(), run_serve(config, listener, token)).await;

    Ok(logged("serve", ended))
}

/// Connections in the pool of the ops routes. `/readyz`, `/status` and the `bt_api_ready` gauge
/// are its only readers.
const OPS_DB_CONNECTIONS: u32 = 2;

async fn run_serve(
    config: config::Serve,
    listener: TcpListener,
    token: CancellationToken,
) -> anyhow::Result<()> {
    let listen_addr = config.api.listen_addr;
    let connecting = async {
        let url = config.database.exposed_url();
        let db = Store::connect(url, PoolSettings::api(config.api.db_max_connections)).await?;
        db.check_version().await?;
        let ops_db = Store::connect(url, PoolSettings::api(OPS_DB_CONNECTIONS)).await?;
        anyhow::Ok((db, ops_db))
    };
    let Some(stores) = unless_cancelled(&token, connecting).await else {
        return Ok(());
    };
    let (db, ops_db) = stores?;
    let pools = vec![("api", db.clone()), ("ops", ops_db.clone())];
    tokio::spawn(report_pools(pools, token.clone()));

    let basket_floor = basket_floor(&VersionTable::seed()?);
    let state = AppState::new(db, ops_db, config.api, basket_floor);
    tokio::spawn(bt_api::refresh_ready_gauge(state.clone(), token.clone()));
    tracing::info!(addr = %listen_addr, "serving the API");
    axum::serve(listener, bt_api::router(state))
        .with_graceful_shutdown(token.cancelled_owned())
        .await?;

    Ok(())
}

/// How often `bt_db_pool_connections` is read from the pools.
const POOL_REPORT_INTERVAL: Duration = Duration::from_secs(5);

/// Sets `bt_db_pool_connections` of each named pool now and then every `POOL_REPORT_INTERVAL`,
/// until `token` is cancelled.
async fn report_pools(pools: Vec<(&'static str, Store)>, token: CancellationToken) {
    let mut ticks = tokio::time::interval(POOL_REPORT_INTERVAL);
    while token.run_until_cancelled(ticks.tick()).await.is_some() {
        for (pool, store) in &pools {
            store.report_connections(pool);
        }
    }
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
        Ok(code) => code,
        // `ingest` and `serve` log their own errors once the logs have started. What reaches
        // here came before, such as a config error, or from a command that writes no log.
        Err(err) => {
            eprintln!("Error: {err:?}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cmd: Cmd) -> anyhow::Result<ExitCode> {
    match cmd {
        Cmd::Chain {
            cmd: ChainCmd::Spec { block },
        } => {
            let chain = node::chain(&config::load::<config::Node>()?.chain).await?;
            let s = block_at(&chain, block).await?;
            println!(
                "block={} hash={:?} executed_by={} state={}",
                s.number, s.hash, s.spec.executed_by, s.spec.state
            );
        }
        Cmd::Chain {
            cmd: ChainCmd::Metadata { block },
        } => {
            let chain = node::chain(&config::load::<config::Node>()?.chain).await?;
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
                    block,
                    rpc_timeout_ms,
                },
        } => {
            let node = config::load::<config::Node>()?;
            let mut limits = node.chain.limits();
            let source = node::source(&node.chain, limits.timeout).await?;
            if let Some(ms) = rpc_timeout_ms {
                limits.timeout = Duration::from_millis(ms);
            }
            let chain = Chain::new(source, limits, CancellationToken::new());
            let at = block_at(&chain, block).await?;
            let (ts, spec) = chain.timestamp(at).await?;
            println!(
                "executed_by={} state={} decoded_with={spec} ts={ts}",
                at.spec.executed_by, at.spec.state
            )
        }
        Cmd::Chain {
            cmd: ChainCmd::Prices { block },
        } => {
            let chain = node::chain(&config::load::<config::Node>()?.chain).await?;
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
            cmd: ChainCmd::Specs { from },
        } => {
            let chain = node::chain(&config::load::<config::Node>()?.chain).await?;
            specs::run(&chain, from).await?
        }
        Cmd::Chain {
            cmd: ChainCmd::Validators { block, stake },
        } => validators::run(&config::load::<config::Node>()?.chain, block, stake).await?,
        Cmd::Fixture {
            cmd: FixtureCmd::Record { block, case, read },
        } => fixture::record(&config::load::<config::Node>()?.chain, block, &case, read).await?,
        Cmd::Metadata {
            cmd: MetadataCmd::Diff,
        } => metadata::diff(&config::load::<config::Node>()).await?,
        Cmd::Migrate => {
            let db = config::load::<config::Db>()?;
            let report = Store::migrate(db.database.exposed_url()).await?;
            if report.applied.is_empty() {
                println!("database is up to date");
            }
            for name in &report.applied {
                println!("applied {name}");
            }
        }
        Cmd::Ingest => return ingest(config::load()?).await,
        Cmd::Openapi => {
            let doc = bt_api::openapi_json().context("cannot serialize the OpenAPI document")?;
            print!("{doc}");
        }
        Cmd::Serve => return serve(config::load_serve()?).await,
        Cmd::Status { watch } => {
            let db = config::load::<config::Db>()?;
            status::run(db.database.exposed_url(), watch).await?
        }
    }
    Ok(ExitCode::SUCCESS)
}

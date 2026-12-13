//! The `bt-indexer` binary.

mod checkpoint;
mod config;
mod exit;
mod fixture;
mod metadata;
mod node;
mod specs;
mod status;
mod validators;

#[cfg(test)]
mod start_test;
#[cfg(test)]
use bt_test_support::ingest as support;

use anyhow::Context;
use bt_api::{AppState, Drained};
use bt_chain::{BlockSource, Chain, Decodes, Item, RetryPolicy, VersionTable, declares};
use bt_domain::{BlockNumber, BlockRef, BlockState, JobName, mode, next_range};
use bt_ingest::{
    BasketsJob, EpochsJob, GAP_CHECK_INTERVAL, HEAD_POLL_INTERVAL, IdentitiesJob, Job, JobModes,
    PricesJob, ReadPlan, RunnerDeps, Stopped, Supervisor, TaskFailed, ValidatorsJob, basket_floor,
    load_specs, open_checkpoint,
};
use bt_store::{IngestLock, PoolSettings, SchemaUse, Store};
use clap::builder::PossibleValuesParser;
use clap::{Parser, Subcommand};
use exit::{Exit, Step, StopCut, WrongRole};
use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// The version that `--version` prints: the crate version and the commit of the build.
const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (commit ",
    env!("BT_GIT_COMMIT"),
    ")"
);

/// Where the settings come from, for the help of each command that reads them.
macro_rules! settings_help {
    () => {
        "Settings come from four layers, each over the one before: the defaults built in, \
         config/default.toml, the file that BT_CONFIG names, and BT_ variables, where __ \
         separates the levels, as in BT_DATABASE__URL for database.url. The node and database \
         URLs come only from BT_CHAIN__URLS, BT_DATABASE__URL and BT_DATABASE__READ_URL."
    };
}

const SETTINGS: &str = settings_help!();

/// The text after `bt-indexer --help`: the settings and the exit codes.
const HELP: &str = concat!(
    settings_help!(),
    "\n\nExit codes:\n",
    "   0  done, or stopped on a signal in time\n",
    "   1  failed while it ran\n",
    "   2  the arguments do not parse\n",
    "   3  a stop on a signal was cut off by the shutdown deadline or a second signal\n",
    "  69  the start failed: the database, its schema, the node, or the listen address\n",
    "  75  another ingest holds the lock of the database\n",
    "  78  the settings do not load, or contradict what the database holds"
);

/// Indexes the Bittensor chain into PostgreSQL and serves it over HTTP.
///
/// Run `migrate`, then `ingest` and `serve`. `chain`, `fixture` and `metadata` are for
/// development.
#[derive(Parser)]
#[command(name = "bt-indexer", version = VERSION, after_help = HELP)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Apply the database migrations.
    #[command(after_help = SETTINGS)]
    Migrate,
    /// Follow the finalized head and run every job until interrupted.
    #[command(after_help = SETTINGS)]
    Ingest,
    /// Serve the HTTP API until interrupted.
    #[command(after_help = SETTINGS)]
    Serve,
    /// Show where each job is, from the database alone.
    #[command(after_help = SETTINGS)]
    Status {
        /// Print the table again every 2 seconds until Ctrl-C.
        #[arg(long)]
        watch: bool,
    },
    /// Show a job's stored checkpoint, or change where a job goes on from.
    Checkpoint {
        #[command(subcommand)]
        cmd: CheckpointCmd,
    },
    /// Print the OpenAPI document of the HTTP API.
    Openapi,
    /// For development: inspect the chain.
    Chain {
        #[command(subcommand)]
        cmd: ChainCmd,
    },
    /// For development: record test fixtures.
    Fixture {
        #[command(subcommand)]
        cmd: FixtureCmd,
    },
    /// For development: compare runtime metadata between specs.
    Metadata {
        #[command(subcommand)]
        cmd: MetadataCmd,
    },
}

#[derive(Subcommand)]
enum CheckpointCmd {
    /// Print every job's checkpoint row, with the start setting it was created with.
    Show,
    /// Delete a job's checkpoint, so that the next `ingest` starts the job again from
    /// `jobs.<job>.start`. The rows the job stored stay. It refuses while `ingest` runs.
    Reset {
        /// The job.
        #[arg(value_parser = job_names())]
        job: String,
        /// Delete the checkpoint. Without it, the command prints what it would do.
        #[arg(long)]
        yes: bool,
    },
    /// Move a job's checkpoint back to a block inside its history, so that the next `ingest`
    /// reads the job again from the block after it. It refuses while `ingest` runs.
    Set {
        /// The job.
        #[arg(value_parser = job_names())]
        job: String,
        /// The block the job has read up to. It is below the job's last block.
        block: BlockNumber,
        /// Move the checkpoint. Without it, the command prints what it would do.
        #[arg(long)]
        yes: bool,
    },
}

/// The names a `<job>` argument takes.
fn job_names() -> PossibleValuesParser {
    PossibleValuesParser::new(JobName::ALL.map(JobName::as_str))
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
        /// Print `hotkey weighted_stake` for the 20 largest validators instead, recomputed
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
/// error is `Ok` with the code of `Exit::of`, and only an error before the logs start is an
/// `Err`.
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
        commit = COMMIT,
        command,
        settings = ?settings,
        "{command} starting"
    );
}

/// The commit the binary is built from, or `unknown` when it was built outside a git checkout.
const COMMIT: &str = env!("BT_GIT_COMMIT");

/// Sets `bt_build_info` to 1, with the version and the commit as labels.
fn report_build() {
    metrics::gauge!(
        "bt_build_info",
        "version" => env!("CARGO_PKG_VERSION"),
        "commit" => COMMIT,
    )
    .set(1.0);
}

/// Logs the error that ended `command` at `error`, with its chain, and returns the exit code of
/// `Exit::of`. A task that failed was logged at `error` by the supervisor, with its task and
/// worker, and a stop cut off at its deadline was logged at `warn` where it was cut, so each of
/// those ends with one `info` line.
fn logged(command: &str, ended: anyhow::Result<()>) -> ExitCode {
    let Err(err) = ended else {
        return ExitCode::SUCCESS;
    };
    let exit = Exit::of(&err);
    if err.is::<TaskFailed>() {
        tracing::info!(command, "{command} stopped, because a task failed");
    } else if exit == Exit::StopCut {
        tracing::info!(command, error = %err, "{command} stopped before every task ended");
    } else {
        tracing::error!(
            command,
            error = format!("{err:#}"),
            "{command} stopped on an error"
        );
    }
    exit.into()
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
    if let Stopped::CutOff { .. } = supervisor.run(config.shutdown_timeout).await? {
        return Err(StopCut::Deadline.into());
    }

    Ok(())
}

/// Takes the ingest lock, checks the database, connects to the node with `connect_node`, and
/// starts the head tracker and then every job. Logs one `info` line per step, and one per job.
/// An error names the step that failed, such as `cannot connect to the node`, or the job whose
/// setup failed.
/// `connect_node` gets the spec table, which the source reads the specs of a block from.
async fn start_ingest<S: BlockSource>(
    config: &config::Ingest,
    token: &CancellationToken,
    connect_node: impl AsyncFnOnce(Arc<RwLock<VersionTable>>) -> anyhow::Result<S>,
) -> anyhow::Result<(IngestLock, Supervisor)> {
    report_build();
    let url = config.database.exposed_url();
    let lock = IngestLock::acquire(url, "bt-indexer ingest lock")
        .await
        .context(Step::TakeLock)?;
    tracing::info!("took the ingest lock");
    let store = Store::connect(url, config.ingest.pool())
        .await
        .context(Step::ConnectDatabase)?;
    store
        .check_version(SchemaUse::Write)
        .await
        .context(Step::CheckSchema)?;
    tracing::info!("connected to the database, whose schema version matches");
    tokio::spawn(report_pools(vec![("ingest", store.clone())], token.clone()));
    let settings = &config.jobs;
    store
        .set_jobs_enabled(&settings.enabled())
        .await
        .context(Step::RecordJobs)?;
    let (table, runtimes) = load_specs(&store).await.context(Step::LoadSpecs)?;
    let (runtimes, fetched_metadata) = runtimes.report_fetched();
    let baskets_floor = basket_floor(&table);
    let table = Arc::new(RwLock::new(table));
    let source = connect_node(Arc::clone(&table))
        .await
        .context(Step::ConnectNode)?;
    tracing::info!("connected to the node");
    let limits = config.chain.limits();
    let node_retry_for = limits.retry.give_up_after;
    let chain = Chain::new(source, limits, token.clone()).with_runtimes(runtimes);
    let tracker = Arc::new(chain.for_worker("head"));
    let head = tracker.finalized_head().await.context(Step::ReadHead)?;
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
    supervisor.spawn_metadata_store(fetched_metadata, store.clone());

    // A job's setup reads blocks by number, and the source labels them with the specs of
    // `table`, which the tracker completes up to each head before it publishes it.
    let published = heads
        .clone()
        .wait_for(Option::is_some)
        .await
        .map(|head| *head);
    let Ok(Some(BlockState { at: head, .. })) = published else {
        return Err(match supervisor.run(config.shutdown_timeout).await {
            Err(failed) => failed.into(),
            Ok(_) => anyhow::anyhow!("the head tracker stopped before it published a head"),
        });
    };

    let jobs = JobStarter {
        head,
        store,
        table,
        chain,
        heads,
        channel_capacity: config.ingest.channel_capacity(),
        commit_retry: config.ingest.commit_retry(),
    };
    let modes = config.ingest.modes();
    let basket_modes = modes.capped(settings.basket_reads());
    jobs.start(&mut supervisor, PricesJob, settings.prices, modes, None)
        .await?;
    jobs.start(
        &mut supervisor,
        ValidatorsJob,
        settings.validators,
        modes,
        None,
    )
    .await?;
    jobs.start(&mut supervisor, EpochsJob, settings.epochs, modes, None)
        .await?;
    jobs.start(
        &mut supervisor,
        BasketsJob,
        settings.baskets,
        basket_modes,
        baskets_floor,
    )
    .await?;
    jobs.start(
        &mut supervisor,
        IdentitiesJob,
        settings.identities,
        modes,
        None,
    )
    .await?;
    // The first check reads the `prices` checkpoint as its setup left it.
    if settings.prices.enabled {
        supervisor.spawn_gap_check(jobs.store.clone(), GAP_CHECK_INTERVAL);
    }

    Ok((lock, supervisor))
}

struct JobStarter<S: BlockSource> {
    head: BlockRef,
    store: Store,
    table: Arc<RwLock<VersionTable>>,
    chain: Chain<S>,
    heads: watch::Receiver<Option<BlockState>>,
    channel_capacity: NonZeroUsize,
    commit_retry: RetryPolicy,
}

impl<S: BlockSource> JobStarter<S> {
    /// Opens the job's checkpoint from `settings.start` and starts the job, or logs that
    /// `jobs.<name>.enabled` turns it off.
    async fn start<J: Job>(
        &self,
        supervisor: &mut Supervisor,
        job: J,
        settings: config::JobSettings,
        modes: JobModes,
        spec_floor: Option<BlockNumber>,
    ) -> anyhow::Result<()> {
        if !settings.enabled {
            tracing::info!(
                worker = J::NAME,
                "a job is turned off by its `enabled` setting, and does not start"
            );
            return Ok(());
        }
        let chain = self.chain.for_worker(J::NAME);
        let start = settings.start;
        let from = open_checkpoint(&self.store, &chain, &job, start, self.head, spec_floor)
            .await
            .context(Step::SetUp(J::NAME))?;
        // The head tracker completes the table up to each head before it publishes it. Nothing
        // completes it downwards, so a job that goes on below the first row cannot run.
        if let Some(range) = next_range(&from, job.keeps(), job.schedule(), self.head.number) {
            let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
            anyhow::ensure!(
                table.spec_at(*range.start()).is_some(),
                "the spec table has no row before block {}, where {} goes on",
                range.start(),
                J::NAME,
            );
        }
        let deps = RunnerDeps {
            chain: Arc::new(chain),
            store: self.store.clone(),
            head: self.heads.clone(),
        };
        tracing::info!(
            worker = J::NAME,
            interval_blocks = job.schedule().interval(),
            start = %start,
            start_block = from.start_block.get(),
            last_block = from.last_block.get(),
            mode = %mode(job.schedule(), from.last_block, self.head.number),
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
        .context(Step::Listen(listen_addr))?;
    let _telemetry = bt_telemetry::init(&config.telemetry)?;
    log_start("serve", &config);
    let token = CancellationToken::new();
    let ended = until_signalled(token.clone(), run_serve(config, listener, token)).await;

    Ok(logged("serve", ended))
}

/// Connections in the pool of the ops routes. `/readyz`, `/status` and the gauges that
/// `refresh_gauges` sets are its only readers.
const OPS_DB_CONNECTIONS: u32 = 2;

async fn run_serve(
    config: config::Serve,
    listener: TcpListener,
    token: CancellationToken,
) -> anyhow::Result<()> {
    report_build();
    let listen_addr = config.api.listen_addr;
    let connecting = async {
        let url = config.database.exposed_read_url();
        let db = Store::connect(url, config.api.pool(config.api.db_max_connections))
            .await
            .context(Step::ConnectDatabase)?;
        db.check_version(SchemaUse::Read)
            .await
            .context(Step::CheckSchema)?;
        refuse_a_writer(&db).await?;
        let ops = PoolSettings {
            application_name: "bt-indexer serve ops",
            ..config.api.pool(OPS_DB_CONNECTIONS)
        };
        let ops_db = Store::connect(url, ops).await?;
        anyhow::Ok((db, ops_db))
    };
    let Some(stores) = unless_cancelled(&token, connecting).await else {
        return Ok(());
    };
    let (db, ops_db) = stores?;
    let pools = vec![("api", db.clone()), ("ops", ops_db.clone())];
    tokio::spawn(report_pools(pools, token.clone()));

    let api = config.api.clone();
    let state = AppState::new(db, ops_db, config.api);
    tokio::spawn(bt_api::refresh_gauges(state.clone(), token.clone()));
    tracing::info!(addr = %listen_addr, "serving the API");
    let deadline = config.shutdown_timeout;
    let app = bt_api::router(state);
    if let Drained::Dropped(_) = bt_api::serve(listener, app, &api, token, deadline).await {
        return Err(StopCut::Deadline.into());
    }

    Ok(())
}

/// Fails when the role of `db` may write a table, so that a bug in a handler cannot change
/// indexed data.
async fn refuse_a_writer(db: &Store) -> anyhow::Result<()> {
    if let (role, Some(table)) = db.writable_table().await? {
        return Err(WrongRole {
            role,
            table: table.to_string(),
        }
        .into());
    }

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

/// Runs `running` to its end, or until SIGTERM or SIGINT, as `until_stopped` says.
///
/// The handlers are installed before `running` is first polled, so a signal during its start
/// stops it too.
async fn until_signalled(
    token: CancellationToken,
    running: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let mut terminated = signal(SignalKind::terminate())?;
    let mut interrupted = signal(SignalKind::interrupt())?;
    let (signals, received) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = terminated.recv() => {}
                _ = interrupted.recv() => {}
            }
            if signals.send(()).is_err() {
                return;
            }
        }
    });

    until_stopped(token, running, received).await
}

/// Runs `running` to its end, or until the first of `signals`. On that signal it cancels
/// `token` and waits for `running`, which must stop on that cancel within its own deadline. A
/// second signal stops the wait at once and returns an error, so an operator can end a stop
/// that hangs.
async fn until_stopped(
    token: CancellationToken,
    running: impl Future<Output = anyhow::Result<()>>,
    mut signals: mpsc::UnboundedReceiver<()>,
) -> anyhow::Result<()> {
    tokio::pin!(running);
    tokio::select! {
        ended = &mut running => return ended,
        Some(()) = signals.recv() => {}
    }
    tracing::info!("stopping on a signal");
    token.cancel();
    tokio::select! {
        ended = &mut running => ended?,
        Some(()) = signals.recv() => {
            return Err(StopCut::SecondSignal.into());
        }
    }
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
            Exit::of(&err).into()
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
        Cmd::Checkpoint { cmd } => {
            let db = config::load::<config::Db>()?;
            let url = db.database.exposed_url();
            let done = match cmd {
                CheckpointCmd::Show => checkpoint::show(url).await?,
                CheckpointCmd::Reset { job, yes } => checkpoint::reset(url, &job, yes).await?,
                CheckpointCmd::Set { job, block, yes } => {
                    checkpoint::set(url, &job, block, yes).await?
                }
            };
            println!("{done}");
        }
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
            let db = config::load::<config::ReadDb>()?;
            status::run(db.database.exposed_read_url(), watch).await?
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod stop_test {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::future::pending;

    /// A first signal cancels the token and waits for the run. A second ends the wait at once,
    /// with an error, while the run still hangs.
    #[tokio::test]
    async fn a_second_signal_stops_a_run_that_hangs_at_once() {
        let token = CancellationToken::new();
        let (signals, received) = mpsc::unbounded_channel();
        let hangs = async { pending::<anyhow::Result<()>>().await };
        let stopping = tokio::spawn(until_stopped(token.clone(), hangs, received));

        signals.send(()).unwrap();
        token.cancelled().await;
        assert!(!stopping.is_finished());
        signals.send(()).unwrap();
        let err = support::within(stopping).await.unwrap().unwrap_err();

        assert_eq!(
            err.to_string(),
            "stopped at once on a second signal, before the tasks ended"
        );
        assert_eq!(Exit::of(&err).code(), 3);
    }

    /// The supervisor has logged a task's failure at `error`, so the end of `ingest` adds no
    /// second `error` line. Any other error is the one line that says why it stopped.
    #[test]
    fn a_failed_task_is_logged_once_at_error_and_any_other_failure_by_the_command() {
        let (events, _recording) = support::Events::record();
        let failed = bt_ingest::TaskFailed {
            task: bt_ingest::Task::Write { job: "prices" },
            error: bt_ingest::RunnerError::UpstreamClosed,
        };

        let codes = [
            logged("ingest", Err(failed.into())),
            logged("serve", Err(anyhow::anyhow!("cannot listen"))),
        ];

        assert_eq!(codes, [ExitCode::FAILURE, ExitCode::FAILURE]);
        assert_eq!(
            events.all(),
            [
                r#"message=ingest stopped, because a task failed command="ingest" "#,
                r#"message=serve stopped on an error command="serve" error="cannot listen" "#,
            ]
        );
    }

    /// After one signal, a run that stops on the cancel ends the wait with its own result.
    #[tokio::test]
    async fn one_signal_waits_for_the_run_to_stop() {
        let token = CancellationToken::new();
        let (signals, received) = mpsc::unbounded_channel();
        let cancelled = token.clone();
        let stops = async move {
            cancelled.cancelled().await;
            anyhow::Ok(())
        };

        signals.send(()).unwrap();
        let ended = support::within(until_stopped(token, stops, received)).await;

        assert!(ended.is_ok(), "{ended:?}");
    }
}

use crate::exit::{Step, StopCut};
use crate::lifecycle::{
    log_start, logged, report_build, report_pools, unless_cancelled, until_signalled,
};
use crate::{config, node};
use anyhow::Context;
use bt_chain::{BlockSource, Chain, RetryPolicy, VersionTable};
use bt_domain::{BlockNumber, BlockRef, mode, next_range};
use bt_ingest::{
    BasketsJob, EpochsJob, GAP_CHECK_INTERVAL, HEAD_POLL_INTERVAL, IdentitiesJob, Job, JobModes,
    PricesJob, ReadPlan, RunnerDeps, Stopped, Supervisor, ValidatorsJob, basket_floor, load_specs,
    open_checkpoint,
};
use bt_store::{IngestLock, SchemaUse, Store};
use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::sync::{Arc, PoisonError, RwLock};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub(crate) async fn ingest(config: config::Ingest) -> anyhow::Result<ExitCode> {
    let _telemetry = bt_telemetry::init(&config.telemetry)?;
    log_start("ingest", &config);
    let token = CancellationToken::new();
    let ended = until_signalled(token.clone(), run_ingest(config, token)).await;

    Ok(logged("ingest", ended))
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
    let (_lock, supervisor) = started?;
    if let Stopped::CutOff { .. } = supervisor.run(config.shutdown_timeout).await? {
        return Err(StopCut::Deadline.into());
    }

    Ok(())
}

pub(crate) async fn start_ingest<S: BlockSource>(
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

    let published = heads
        .clone()
        .wait_for(Option::is_some)
        .await
        .map(|head| *head);
    let Ok(Some(head)) = published else {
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
    heads: watch::Receiver<Option<BlockRef>>,
    channel_capacity: NonZeroUsize,
    commit_retry: RetryPolicy,
}

impl<S: BlockSource> JobStarter<S> {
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

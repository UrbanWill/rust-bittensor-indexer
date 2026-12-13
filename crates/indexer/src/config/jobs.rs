//! The `jobs` section: where each job starts, and whether `ingest` runs it.

use bt_domain::{JobName, Start};
use bt_ingest::{BasketsJob, EpochsJob, IdentitiesJob, Job, PricesJob, ValidatorsJob};
use serde::Deserialize;
use std::num::NonZeroUsize;

/// One job's settings: `jobs.<name>.start` and `jobs.<name>.enabled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct JobSettings {
    /// Where the job starts on its first run.
    pub start: Start,
    /// Whether `ingest` runs the job.
    pub enabled: bool,
}

/// The `jobs.*` settings. A key that is missing takes the job's default.
#[derive(Debug, Deserialize)]
#[serde(try_from = "RawJobs")]
pub(crate) struct JobsConfig {
    /// `jobs.prices.*`.
    pub prices: JobSettings,
    /// `jobs.validators.*`.
    pub validators: JobSettings,
    /// `jobs.epochs.*`.
    pub epochs: JobSettings,
    /// `jobs.baskets.*`.
    pub baskets: JobSettings,
    /// `jobs.identities.*`.
    pub identities: JobSettings,
    basket_reads: NonZeroUsize,
}

impl JobsConfig {
    /// The most snapshots the `baskets` job reads at once, `jobs.baskets.concurrency`.
    pub(crate) fn basket_reads(&self) -> NonZeroUsize {
        self.basket_reads
    }

    /// Each job's name with whether `ingest` runs it.
    pub(crate) fn enabled(&self) -> [(JobName, bool); 5] {
        [
            (JobName::Prices, self.prices.enabled),
            (JobName::Validators, self.validators.enabled),
            (JobName::Epochs, self.epochs.enabled),
            (JobName::Baskets, self.baskets.enabled),
            (JobName::Identities, self.identities.enabled),
        ]
    }
}

impl Default for JobsConfig {
    fn default() -> Self {
        let job = |start| JobSettings {
            start,
            enabled: true,
        };
        JobsConfig {
            prices: job(PricesJob::DEFAULT_START),
            validators: job(ValidatorsJob::DEFAULT_START),
            epochs: job(EpochsJob::DEFAULT_START),
            baskets: job(BasketsJob::DEFAULT_START),
            identities: job(IdentitiesJob::DEFAULT_START),
            basket_reads: BasketsJob::DEFAULT_CONCURRENCY,
        }
    }
}

/// The `jobs.*` keys as a file or the environment gives them, before each takes its default.
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawJobs {
    prices: RawJob,
    validators: RawJob,
    epochs: RawJob,
    baskets: RawBaskets,
    identities: RawJob,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawJob {
    start: Option<String>,
    enabled: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawBaskets {
    start: Option<String>,
    enabled: Option<bool>,
    concurrency: Option<NonZeroUsize>,
}

impl TryFrom<RawJobs> for JobsConfig {
    type Error = String;

    fn try_from(raw: RawJobs) -> Result<Self, String> {
        let defaults = JobsConfig::default();
        let baskets = RawJob {
            start: raw.baskets.start,
            enabled: raw.baskets.enabled,
        };
        Ok(JobsConfig {
            prices: job(&PricesJob, &raw.prices, defaults.prices)?,
            validators: job(&ValidatorsJob, &raw.validators, defaults.validators)?,
            epochs: job(&EpochsJob, &raw.epochs, defaults.epochs)?,
            baskets: job(&BasketsJob, &baskets, defaults.baskets)?,
            identities: job(&IdentitiesJob, &raw.identities, defaults.identities)?,
            basket_reads: raw.baskets.concurrency.unwrap_or(defaults.basket_reads),
        })
    }
}

/// The settings of `job`: each key of `raw` that is set, and `default` for the rest. A start
/// that is no start, or that does not fit the job, is an error that names the key.
fn job<J: Job>(job: &J, raw: &RawJob, default: JobSettings) -> Result<JobSettings, String> {
    let name = J::NAME;
    let start = match &raw.start {
        Some(text) => text
            .parse::<Start>()
            .map_err(|err| format!("jobs.{name}.start: {err}"))?,
        None => default.start,
    };
    start
        .fits(job.keeps())
        .map_err(|err| format!("jobs.{name}.start is `{start}`: {err}"))?;

    Ok(JobSettings {
        start,
        enabled: raw.enabled.unwrap_or(default.enabled),
    })
}

use bt_domain::{JobName, Start};
use bt_ingest::{BasketsJob, EpochsJob, IdentitiesJob, Job, PricesJob, ValidatorsJob};
use serde::Deserialize;
use std::num::NonZeroUsize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct JobSettings {
    pub start: Start,
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "RawJobs")]
pub(crate) struct JobsConfig {
    pub prices: JobSettings,
    pub validators: JobSettings,
    pub epochs: JobSettings,
    pub baskets: JobSettings,
    pub identities: JobSettings,
    basket_reads: NonZeroUsize,
}

impl JobsConfig {
    pub(crate) fn basket_reads(&self) -> NonZeroUsize {
        self.basket_reads
    }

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

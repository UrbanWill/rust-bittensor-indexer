//! The configuration of the `bt-indexer` binary.
//!
//! Four layers merge, and a later one overrides an earlier one: the defaults compiled into the
//! crates, `config/default.toml`, the file named by `BT_CONFIG`, and the `BT_` variables, where
//! `__` separates levels. A command that differs in a default, as `serve` does in its metrics
//! address, sets that default between `config/default.toml` and the `BT_CONFIG` file. Each
//! command loads only the sections it reads, so `serve` starts with no node URL. The node URLs
//! and the database URLs are secrets, which no `Debug` output or load error shows.

use bt_api::ApiConfig;
use bt_chain::{
    DEFAULT_IN_FLIGHT, DEFAULT_PER_SECOND, DEFAULT_RETRY_FOR, DEFAULT_TIMEOUT, RetryPolicy,
    RpcLimits,
};
use bt_domain::{JobName, Start};
use bt_ingest::{
    BasketsJob, BatchSettings, DEFAULT_CHANNEL_CAPACITY, DEFAULT_COMMIT_RETRY_FOR,
    DEFAULT_SHUTDOWN_TIMEOUT, EpochsJob, IdentitiesJob, Job, JobModes, ModeSettings, PricesJob,
    ValidatorsJob, commit_policy,
};
use bt_store::PoolSettings;
use bt_telemetry::TelemetryConfig;
use figment::providers::{Env, Format, Serialized, Toml};
use figment::value::{Dict, Value};
use figment::{Figment, Source};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde::de::{self, DeserializeOwned, Deserializer, SeqAccess, Visitor};
use std::env;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;
use url::Url;

const DEFAULT_FILE: &str = include_str!("../../../config/default.toml");

const SERVE_METRICS_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9101);

/// The `chain.*` settings.
#[derive(Debug, Deserialize)]
pub(crate) struct ChainConfig {
    urls: Urls,
    #[serde(default = "default_per_second")]
    rpc_max_per_second: NonZeroU32,
    #[serde(default = "default_in_flight")]
    rpc_max_in_flight: NonZeroUsize,
    #[serde(with = "humantime_serde", default = "default_timeout")]
    rpc_timeout: Duration,
    #[serde(with = "humantime_serde", default = "default_retry_for")]
    rpc_retry_for: Duration,
}

fn default_per_second() -> NonZeroU32 {
    DEFAULT_PER_SECOND
}

fn default_in_flight() -> NonZeroUsize {
    DEFAULT_IN_FLIGHT
}

fn default_timeout() -> Duration {
    DEFAULT_TIMEOUT
}

fn default_retry_for() -> Duration {
    DEFAULT_RETRY_FOR
}

impl ChainConfig {
    /// The node URL, with its key, as the list of one that `connect` takes. Pass it to the
    /// client and nowhere else.
    pub(crate) fn exposed_urls(&self) -> Vec<String> {
        self.urls
            .0
            .iter()
            .map(|url| url.expose_secret().to_owned())
            .collect()
    }

    /// The limits every node call passes. A call that keeps failing with a retryable error is
    /// made again until it has gone `chain.rpc_retry_for` without a success.
    pub(crate) fn limits(&self) -> RpcLimits {
        let retry = RetryPolicy {
            give_up_after: self.rpc_retry_for,
            ..RetryPolicy::default()
        };
        RpcLimits::new(
            self.rpc_max_per_second,
            self.rpc_max_in_flight,
            self.rpc_timeout,
            retry,
        )
    }
}

#[derive(Debug)]
struct Urls(Vec<SecretString>);

impl<'de> Deserialize<'de> for Urls {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UrlsVisitor;

        impl<'de> Visitor<'de> for UrlsVisitor {
            type Value = Urls;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("one URL, as a string or as a list of one")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Urls, E> {
                urls(text.split(','))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Urls, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<String>()? {
                    items.push(item);
                }
                urls(items.iter().map(String::as_str))
            }
        }

        deserializer.deserialize_any(UrlsVisitor)
    }
}

fn urls<'a, E: de::Error>(items: impl Iterator<Item = &'a str>) -> Result<Urls, E> {
    let mut valid = Vec::new();
    for (place, item) in items.map(str::trim).filter(|s| !s.is_empty()).enumerate() {
        Url::parse(item).map_err(|_| E::custom(format!("URL {} is not valid", place + 1)))?;
        valid.push(SecretString::from(item));
    }
    match valid.len() {
        0 => Err(E::custom("holds no URL")),
        1 => Ok(Urls(valid)),
        // The client connects to one URL and never moves to another, so a second URL would
        // promise a failover that does not exist.
        held => Err(E::custom(format!(
            "chain.urls holds {held} URLs. Failover between nodes does not exist yet, so set \
             exactly one URL"
        ))),
    }
}

/// The `database.*` settings.
#[derive(Debug, Deserialize)]
pub(crate) struct DatabaseConfig {
    #[serde(deserialize_with = "database_url")]
    url: SecretString,
}

fn database_url<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SecretString, D::Error> {
    let url = SecretString::deserialize(deserializer)?;
    Url::parse(url.expose_secret()).map_err(|_| de::Error::custom("is not a valid URL"))?;

    Ok(url)
}

impl DatabaseConfig {
    /// The URL, with its password. Pass it to the pool and nowhere else.
    pub(crate) fn exposed_url(&self) -> &str {
        self.url.expose_secret()
    }
}

/// The `database.read_url` setting, the URL of a role that only reads.
#[derive(Debug, Deserialize)]
pub(crate) struct ReadDatabaseConfig {
    #[serde(deserialize_with = "database_url")]
    read_url: SecretString,
}

impl ReadDatabaseConfig {
    /// The URL, with its password. Pass it to the pool and nowhere else.
    pub(crate) fn exposed_read_url(&self) -> &str {
        self.read_url.expose_secret()
    }
}

/// The `ingest.*` settings.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub(crate) struct IngestConfig {
    db_max_connections: NonZeroU32,
    #[serde(with = "humantime_serde")]
    acquire_timeout: Duration,
    #[serde(with = "humantime_serde")]
    statement_timeout: Duration,
    #[serde(with = "humantime_serde")]
    commit_retry_for: Duration,
    channel_capacity: NonZeroUsize,
    backfill: BackfillConfig,
    live: LiveConfig,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct BackfillConfig {
    concurrency: NonZeroUsize,
    batch_blocks: NonZeroUsize,
    #[serde(with = "humantime_serde")]
    batch_max_wait: Duration,
}

impl Default for BackfillConfig {
    fn default() -> Self {
        let ModeSettings { concurrency, batch } = ModeSettings::BACKFILL;
        BackfillConfig {
            concurrency,
            batch_blocks: batch.blocks,
            batch_max_wait: batch.max_wait,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct LiveConfig {
    concurrency: NonZeroUsize,
    batch_blocks: NonZeroUsize,
}

impl Default for LiveConfig {
    fn default() -> Self {
        let ModeSettings { concurrency, batch } = ModeSettings::LIVE;
        LiveConfig {
            concurrency,
            batch_blocks: batch.blocks,
        }
    }
}

impl Default for IngestConfig {
    fn default() -> Self {
        let pool = PoolSettings::ingest();
        IngestConfig {
            db_max_connections: NonZeroU32::new(pool.max_connections).unwrap_or(NonZeroU32::MIN),
            acquire_timeout: pool.acquire_timeout,
            statement_timeout: pool.statement_timeout,
            commit_retry_for: DEFAULT_COMMIT_RETRY_FOR,
            channel_capacity: DEFAULT_CHANNEL_CAPACITY,
            backfill: BackfillConfig::default(),
            live: LiveConfig::default(),
        }
    }
}

impl IngestConfig {
    /// How the ingest pool connects.
    pub(crate) fn pool(&self) -> PoolSettings {
        PoolSettings {
            max_connections: self.db_max_connections.get(),
            acquire_timeout: self.acquire_timeout,
            statement_timeout: self.statement_timeout,
            ..PoolSettings::ingest()
        }
    }

    /// How a writer makes a failed commit again: until the commit has gone
    /// `ingest.commit_retry_for` without a success.
    pub(crate) fn commit_retry(&self) -> RetryPolicy {
        commit_policy(self.commit_retry_for)
    }

    /// Blocks in the channel from a job's reads to its writer.
    pub(crate) fn channel_capacity(&self) -> NonZeroUsize {
        self.channel_capacity
    }

    /// What every job reads and commits with in each mode.
    pub(crate) fn modes(&self) -> JobModes {
        JobModes {
            backfill: ModeSettings {
                concurrency: self.backfill.concurrency,
                batch: BatchSettings {
                    blocks: self.backfill.batch_blocks,
                    max_wait: self.backfill.batch_max_wait,
                },
            },
            live: ModeSettings {
                concurrency: self.live.concurrency,
                batch: BatchSettings {
                    blocks: self.live.batch_blocks,
                    ..BatchSettings::LIVE
                },
            },
        }
    }
}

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

/// What a command that only calls the node reads.
#[derive(Debug, Deserialize)]
pub(crate) struct Node {
    /// The node and its limits.
    pub chain: ChainConfig,
}

/// What a command that uses the database as the writer reads.
#[derive(Debug, Deserialize)]
pub(crate) struct Db {
    /// The database URL.
    pub database: DatabaseConfig,
}

/// What a command that only reads the database reads.
#[derive(Debug, Deserialize)]
pub(crate) struct ReadDb {
    /// The URL of the role that only reads.
    pub database: ReadDatabaseConfig,
}

/// What `ingest` reads.
#[derive(Debug, Deserialize)]
pub(crate) struct Ingest {
    /// The node and its limits.
    pub chain: ChainConfig,
    /// The database URL.
    pub database: DatabaseConfig,
    /// The pool, the channel, and the reads.
    #[serde(default)]
    pub ingest: IngestConfig,
    /// What each job indexes.
    #[serde(default)]
    pub jobs: JobsConfig,
    /// Logs, spans, and metrics.
    #[serde(default)]
    pub telemetry: TelemetryConfig,
    /// Time to wait for tasks to finish, `shutdown_timeout`.
    #[serde(with = "humantime_serde", default = "default_shutdown_timeout")]
    pub shutdown_timeout: Duration,
}

fn default_shutdown_timeout() -> Duration {
    DEFAULT_SHUTDOWN_TIMEOUT
}

/// What `serve` reads. It needs no node URL.
#[derive(Debug, Deserialize)]
pub(crate) struct Serve {
    /// The URL of the role that only reads.
    pub database: ReadDatabaseConfig,
    /// The listen address and the limits of the API.
    #[serde(default)]
    pub api: ApiConfig,
    /// Logs, spans, and metrics. Its `metrics_addr` defaults to `127.0.0.1:9101`.
    #[serde(default)]
    pub telemetry: TelemetryConfig,
    /// Time to wait for the requests in flight when the process stops, `shutdown_timeout`.
    #[serde(with = "humantime_serde", default = "default_shutdown_timeout")]
    pub shutdown_timeout: Duration,
}

const SECRETS: [&str; 3] = ["chain.urls", "database.url", "database.read_url"];

/// Keys that no longer exist, each with what to set in its place. A value for one is an error,
/// so a setting is never dropped without a message.
const REMOVED: [(&str, &str); 4] = [
    (
        "chain.rpc_max_retries",
        "A call is now retried for a time, not for a count of attempts. Set \
         chain.rpc_retry_for to that time, such as `10m`",
    ),
    (
        "ingest.live_threshold",
        "A job is behind when it is more than 50 blocks below the head, one rule for its \
         settings and for /readyz, and no key sets it",
    ),
    (
        "api.max_lag_blocks",
        "A job is behind when it is more than 50 blocks below the head, one rule for its \
         settings and for /readyz, and no key sets it",
    ),
    (
        "jobs.prices.history",
        "Set jobs.prices.start in its place: `window:2d` for a history of `2d`, and `full` as \
         before",
    ),
];

/// What a key takes.
#[derive(Clone, Copy, Debug)]
enum Takes {
    /// A whole number from the first to the second, both included.
    Count(u64, u64),
    /// A duration such as `30s`, from the first to the second, both included.
    Time(Duration, Duration),
    /// A value whose own type checks it, such as an address, a URL, or a start.
    Typed,
}

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

const fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// Every key of every command, with what it takes. A key that is not here is an error, so a
/// misspelt key or `BT_` variable never falls back to the default without a message. A count or
/// a time outside its range is an error that names the key and the range.
const KEYS: [(&str, Takes); 41] = [
    ("shutdown_timeout", Takes::Time(secs(1), secs(HOUR))),
    ("chain.urls", Takes::Typed),
    ("chain.rpc_max_per_second", Takes::Count(1, 100_000)),
    ("chain.rpc_max_in_flight", Takes::Count(1, 1_024)),
    ("chain.rpc_timeout", Takes::Time(secs(1), secs(HOUR))),
    ("chain.rpc_retry_for", Takes::Time(secs(1), secs(7 * DAY))),
    ("database.url", Takes::Typed),
    ("database.read_url", Takes::Typed),
    ("ingest.db_max_connections", Takes::Count(1, 1_000)),
    (
        "ingest.acquire_timeout",
        Takes::Time(millis(100), secs(10 * MINUTE)),
    ),
    ("ingest.statement_timeout", Takes::Time(secs(1), secs(DAY))),
    ("ingest.commit_retry_for", Takes::Time(secs(1), secs(DAY))),
    ("ingest.channel_capacity", Takes::Count(1, 65_536)),
    ("ingest.backfill.concurrency", Takes::Count(1, 256)),
    ("ingest.backfill.batch_blocks", Takes::Count(1, 100_000)),
    (
        "ingest.backfill.batch_max_wait",
        Takes::Time(secs(0), secs(10 * MINUTE)),
    ),
    ("ingest.live.concurrency", Takes::Count(1, 256)),
    ("ingest.live.batch_blocks", Takes::Count(1, 1_000)),
    ("jobs.prices.enabled", Takes::Typed),
    ("jobs.prices.start", Takes::Typed),
    ("jobs.validators.enabled", Takes::Typed),
    ("jobs.validators.start", Takes::Typed),
    ("jobs.epochs.enabled", Takes::Typed),
    ("jobs.epochs.start", Takes::Typed),
    ("jobs.baskets.enabled", Takes::Typed),
    ("jobs.baskets.start", Takes::Typed),
    ("jobs.baskets.concurrency", Takes::Count(1, 64)),
    ("jobs.identities.enabled", Takes::Typed),
    ("jobs.identities.start", Takes::Typed),
    ("api.listen_addr", Takes::Typed),
    ("api.db_max_connections", Takes::Count(1, 1_000)),
    ("api.max_concurrent_requests", Takes::Count(1, 100_000)),
    ("api.response_cache_bytes", Takes::Count(0, 64 << 30)),
    (
        "api.header_read_timeout",
        Takes::Time(millis(100), secs(10 * MINUTE)),
    ),
    ("api.max_connections", Takes::Count(1, 1_000_000)),
    (
        "api.request_timeout",
        Takes::Time(millis(100), secs(10 * MINUTE)),
    ),
    (
        "api.statement_timeout",
        Takes::Time(millis(1), secs(10 * MINUTE)),
    ),
    (
        "api.acquire_timeout",
        Takes::Time(millis(1), secs(10 * MINUTE)),
    ),
    ("telemetry.log_format", Takes::Typed),
    ("telemetry.metrics_addr", Takes::Typed),
    ("telemetry.otlp_endpoint", Takes::Typed),
];

/// Fails on the first key of `layers` that `KEYS` lacks, or whose count or time is out of its
/// range. The error names the key, and for an unknown key the known key nearest to it.
fn check_keys(layers: &Figment) -> Result<(), String> {
    let tree: Dict = layers.extract().map_err(|err| err.to_string())?;
    let mut leaves = Vec::new();
    flatten("", &tree, &mut leaves);
    for (key, value) in leaves {
        let Some(&(_, takes)) = KEYS.iter().find(|(name, _)| *name == key) else {
            return Err(unknown(layers, &key));
        };
        check(&key, &value, takes)?;
    }
    Ok(())
}

/// Each leaf of `dict` with its dotted key.
fn flatten(prefix: &str, dict: &Dict, leaves: &mut Vec<(String, Value)>) {
    for (name, value) in dict {
        let key = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        match value {
            Value::Dict(_, inner) => flatten(&key, inner, leaves),
            leaf => leaves.push((key, leaf.clone())),
        }
    }
}

fn unknown(layers: &Figment, key: &str) -> String {
    let source = layers.find_metadata(key).and_then(|md| md.source.as_ref());
    let named = match source {
        Some(Source::File(path)) => format!("{key}, in {}, is not a setting", path.display()),
        _ => format!(
            "{key}, from the variable {}, is not a setting",
            variable(key)
        ),
    };
    let nearest = KEYS
        .iter()
        .map(|(name, _)| (edit_distance(key, name), *name))
        .min()
        .filter(|(distance, _)| *distance <= (key.len() / 4).max(3));
    match nearest {
        Some((_, name)) => format!("{named}. Did you mean {name}?"),
        None => named,
    }
}

/// The `BT_` variable that sets `key`.
fn variable(key: &str) -> String {
    format!("BT_{}", key.to_uppercase().replace('.', "__"))
}

/// A value as an error shows it: a string as it was set, and any other value as JSON.
fn shown(value: &Value) -> String {
    match value {
        Value::String(_, text) => text.clone(),
        Value::Num(..) => value
            .to_i128()
            .map(|n| n.to_string())
            .or_else(|| value.to_u128().map(|n| n.to_string()))
            .unwrap_or_else(|| "a number".to_owned()),
        _ => "not a number or a time".to_owned(),
    }
}

/// The edits of one character that turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.chars().count()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut next = Vec::with_capacity(row.len());
        next.push(i + 1);
        for ((cb, diagonal), above) in b.chars().zip(&row).zip(row.iter().skip(1)) {
            let left = next.last().copied().unwrap_or(i + 1);
            next.push(
                (above + 1)
                    .min(left + 1)
                    .min(diagonal + usize::from(ca != cb)),
            );
        }
        row = next;
    }
    row.last().copied().unwrap_or(0)
}

fn check(key: &str, value: &Value, takes: Takes) -> Result<(), String> {
    match takes {
        Takes::Typed => Ok(()),
        Takes::Count(min, max) => {
            let count = match value {
                Value::Num(..) => value
                    .to_u128()
                    .and_then(|n| u64::try_from(n).ok())
                    .or_else(|| value.to_i128().and_then(|n| u64::try_from(n).ok())),
                Value::String(_, text) => text.trim().parse().ok(),
                _ => None,
            };
            match count {
                Some(n) if (min..=max).contains(&n) => Ok(()),
                _ => Err(format!(
                    "{key} is {}. It takes a whole number from {min} to {max}",
                    shown(value)
                )),
            }
        }
        Takes::Time(min, max) => {
            let time = value
                .as_str()
                .and_then(|text| humantime_serde::re::humantime::parse_duration(text).ok());
            match time {
                Some(t) if (min..=max).contains(&t) => Ok(()),
                _ => Err(format!(
                    "{key} is {}. It takes a time from {} to {}, such as `30s`",
                    shown(value),
                    humantime_serde::re::humantime::format_duration(min),
                    humantime_serde::re::humantime::format_duration(max)
                )),
            }
        }
    }
}

/// Loads the sections `T` reads, and fails with the key's name for a missing or invalid value.
/// A secret in a file is an error, because secrets come only from the environment.
pub(crate) fn load<T: DeserializeOwned>() -> Result<T, Box<figment::Error>> {
    extract(Figment::new(), DEFAULT_FILE)
}

/// Loads `Serve`, whose default for `telemetry.metrics_addr` is 9101. Fails when
/// `api.max_concurrent_requests` admits more requests than `api.db_max_connections` serves.
pub(crate) fn load_serve() -> Result<Serve, Box<figment::Error>> {
    let defaults = Figment::from(Serialized::default(
        "telemetry.metrics_addr",
        SERVE_METRICS_ADDR,
    ));
    let serve: Serve = extract(defaults, DEFAULT_FILE)?;
    serve
        .api
        .validate()
        .map_err(|message| Box::new(figment::Error::from(message)))?;

    Ok(serve)
}

/// The `BT_` variables that are not settings: `BT_CONFIG` names the file, and the tests and
/// `scripts/test-db.sh` read the other two.
const NOT_SETTINGS: &[&str] = &["config", "test_database_url", "test_db_name"];

fn extract<T: DeserializeOwned>(
    command_defaults: Figment,
    default_file: &str,
) -> Result<T, Box<figment::Error>> {
    let mut layers = Figment::from(Toml::string(default_file)).merge(command_defaults);
    if let Some(path) = env::var_os("BT_CONFIG") {
        if !std::path::Path::new(&path).is_file() {
            let message = format!("BT_CONFIG names {path:?}, which is not a file");
            return Err(Box::new(figment::Error::from(message)));
        }
        layers = layers.merge(Toml::file(path));
    }
    if let Some(key) = SECRETS.iter().find(|key| layers.contains(key)) {
        let message =
            format!("{key} is a secret, so no file may hold it. Set it in the environment");
        return Err(Box::new(figment::Error::from(message)));
    }
    let layers = layers.merge(Env::prefixed("BT_").split("__").ignore(NOT_SETTINGS));
    if let Some((removed, instead)) = REMOVED.iter().find(|(key, _)| layers.contains(key)) {
        let message = format!("{removed} was removed. {instead}");
        return Err(Box::new(figment::Error::from(message)));
    }
    check_keys(&layers).map_err(|message| Box::new(figment::Error::from(message)))?;
    layers.extract().map_err(Box::new)
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
mod tests {
    use super::*;
    use bt_domain::BlockNumber;
    use figment::Jail;

    const NODE: &str = "wss://example.invalid:443";
    const DATABASE: &str = "postgres://bt:pw@127.0.0.1:5432/bt";
    const READ: &str = "postgres://bt_reader:pw@127.0.0.1:5432/bt";

    /// Runs `body` with `vars` and no other variable, but `BT_DATABASE__READ_URL` at `READ`
    /// when `vars` does not set it.
    fn with_env(vars: &[(&str, &str)], body: impl FnOnce(&mut Jail) -> figment::error::Result<()>) {
        Jail::expect_with(|jail| {
            jail.clear_env();
            jail.set_env("BT_DATABASE__READ_URL", READ);
            for (name, value) in vars {
                jail.set_env(name, value);
            }
            body(jail)
        });
    }

    fn debug<T: fmt::Debug>(value: &T) -> String {
        format!("{value:?}")
    }

    #[test]
    fn config_bare_url_loads() {
        with_env(&[("BT_CHAIN__URLS", NODE)], |_| {
            let node = load::<Node>().unwrap();
            assert_eq!(node.chain.exposed_urls(), [NODE]);
            Ok(())
        });
    }

    #[test]
    fn config_list_of_one_url_loads() {
        with_env(&[("BT_CHAIN__URLS", r#"["wss://a.invalid"]"#)], |_| {
            let node = load::<Node>().unwrap();
            assert_eq!(node.chain.exposed_urls(), ["wss://a.invalid"]);
            Ok(())
        });
    }

    #[test]
    fn config_two_urls_are_rejected_without_printing_either() {
        let split_on_a_comma = "wss://first.invalid/?apikey=s3cr3t,wss://second.invalid:443/k3y";
        let list = r#"["wss://first.invalid/?apikey=s3cr3t", "wss://second.invalid:443/k3y"]"#;
        for two in [split_on_a_comma, list] {
            with_env(&[("BT_CHAIN__URLS", two)], |_| {
                let err = load::<Node>().unwrap_err().to_string();
                assert!(
                    err.starts_with(
                        "chain.urls holds 2 URLs. Failover between nodes does not exist yet, \
                         so set exactly one URL"
                    ),
                    "{err}"
                );
                for part in ["first", "second", "invalid", "s3cr3t", "k3y", "443"] {
                    assert!(!err.contains(part), "{err}");
                }
                Ok(())
            });
        }
    }

    #[test]
    fn config_file_must_not_hold_a_secret() {
        let files = [
            (
                r#"chain.urls = ["wss://a.invalid/?apikey=s3cr3t"]"#,
                "chain.urls",
            ),
            (
                r#"database.url = "postgres://bt:s3cr3t@db.invalid/bt""#,
                "database.url",
            ),
            (
                r#"database.read_url = "postgres://bt:s3cr3t@db.invalid/bt""#,
                "database.read_url",
            ),
        ];
        for (file, key) in files {
            let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
            with_env(&vars, |jail| {
                jail.create_file("secret.toml", file)?;
                jail.set_env("BT_CONFIG", "secret.toml");
                let err = load::<Ingest>().unwrap_err().to_string();
                assert!(err.contains(key), "{err}");
                assert!(err.contains("environment"), "{err}");
                assert!(!err.contains("s3cr3t"), "{err}");
                Ok(())
            });
        }
    }

    #[test]
    fn config_debug_shows_no_secret() {
        let node = "wss://example.invalid:443/?apikey=s3cr3t";
        let database = "postgres://bt:s3cr3t@127.0.0.1:5432/bt";
        with_env(
            &[
                ("BT_CHAIN__URLS", node),
                ("BT_DATABASE__URL", database),
                ("BT_DATABASE__READ_URL", database),
            ],
            |_| {
                let ingest = load::<Ingest>().unwrap();
                for part in ["s3cr3t", "example.invalid", "127.0.0.1:5432"] {
                    assert!(!debug(&ingest).contains(part), "{part}");
                }
                assert_eq!(ingest.chain.exposed_urls(), [node]);
                assert_eq!(ingest.database.exposed_url(), database);
                let serve = load_serve().unwrap();
                assert!(!debug(&serve).contains("s3cr3t"));
                assert_eq!(serve.database.exposed_read_url(), database);
                Ok(())
            },
        );
    }

    #[test]
    fn config_error_shows_no_secret() {
        let bad_node = "not a url s3cr3t";
        with_env(&[("BT_CHAIN__URLS", bad_node)], |_| {
            let err = load::<Node>().unwrap_err().to_string();
            assert!(err.contains("CHAIN.URLS"), "{err}");
            assert!(!err.contains("s3cr3t"), "{err}");
            Ok(())
        });
        let listed = format!("{NODE},{bad_node}");
        with_env(&[("BT_CHAIN__URLS", listed.as_str())], |_| {
            let err = load::<Node>().unwrap_err().to_string();
            assert!(!err.contains("s3cr3t"), "{err}");
            Ok(())
        });
        with_env(&[("BT_DATABASE__URL", "s3cr3t")], |_| {
            let err = load::<Db>().unwrap_err().to_string();
            assert!(err.contains("DATABASE.URL"), "{err}");
            assert!(!err.contains("s3cr3t"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn config_ingest_without_node_urls_names_the_key() {
        with_env(&[("BT_DATABASE__URL", DATABASE)], |_| {
            let err = load::<Ingest>().unwrap_err().to_string();
            assert!(err.contains("missing field `urls`"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn config_commands_that_read_no_node_load_without_one() {
        with_env(&[("BT_DATABASE__URL", DATABASE)], |_| {
            assert_eq!(load::<Db>().unwrap().database.exposed_url(), DATABASE);
            let status = load::<ReadDb>().unwrap();
            assert_eq!(status.database.exposed_read_url(), READ);
            assert_eq!(load_serve().unwrap().database.exposed_read_url(), READ);
            Ok(())
        });
    }

    /// `serve` and `status` read with the role of `database.read_url`, and never fall back to
    /// the writer's URL.
    #[test]
    fn config_serve_and_status_need_the_read_url() {
        Jail::expect_with(|jail| {
            jail.clear_env();
            jail.set_env("BT_DATABASE__URL", DATABASE);
            for err in [
                load_serve().unwrap_err().to_string(),
                load::<ReadDb>().unwrap_err().to_string(),
            ] {
                assert!(err.contains("missing field `read_url`"), "{err}");
            }
            Ok(())
        });
    }

    #[test]
    fn config_serve_refuses_to_admit_more_requests_than_the_pool_serves() {
        let refused = [
            (vec![("BT_API__MAX_CONCURRENT_REQUESTS", "21")], (21, 20)),
            (vec![("BT_API__DB_MAX_CONNECTIONS", "19")], (20, 19)),
            (
                vec![
                    ("BT_API__MAX_CONCURRENT_REQUESTS", "64"),
                    ("BT_API__DB_MAX_CONNECTIONS", "8"),
                ],
                (64, 8),
            ),
        ];
        for (mut vars, (requests, connections)) in refused {
            vars.push(("BT_DATABASE__URL", DATABASE));
            with_env(&vars, |_| {
                let err = load_serve().unwrap_err().to_string();
                assert_eq!(
                    err,
                    format!(
                        "api.max_concurrent_requests is {requests}, and api.db_max_connections \
                         is {connections}. One request holds up to 1 of those connections at a \
                         time, so the pool serves {connections} requests at once. Set \
                         api.max_concurrent_requests to {connections} or less, or raise \
                         api.db_max_connections"
                    )
                );
                Ok(())
            });
        }
    }

    #[test]
    fn config_serve_admits_as_many_requests_as_the_pool_serves_and_fewer() {
        let accepted = [
            (vec![], (20, 20)),
            (vec![("BT_API__MAX_CONCURRENT_REQUESTS", "2")], (2, 20)),
            (
                vec![
                    ("BT_API__MAX_CONCURRENT_REQUESTS", "40"),
                    ("BT_API__DB_MAX_CONNECTIONS", "40"),
                ],
                (40, 40),
            ),
        ];
        for (mut vars, (requests, connections)) in accepted {
            vars.push(("BT_DATABASE__URL", DATABASE));
            with_env(&vars, |_| {
                let api = load_serve().unwrap().api;
                assert_eq!(
                    (api.max_concurrent_requests, api.db_max_connections),
                    (requests, connections)
                );
                Ok(())
            });
        }
    }

    #[test]
    fn config_serve_refuses_a_header_read_timeout_or_a_connection_cap_of_0() {
        for (var, value, error) in [
            (
                "BT_API__HEADER_READ_TIMEOUT",
                "0s",
                "api.header_read_timeout is 0s. It takes a time from 100ms to 10m, such as `30s`",
            ),
            (
                "BT_API__MAX_CONNECTIONS",
                "0",
                "api.max_connections is 0. It takes a whole number from 1 to 1000000",
            ),
        ] {
            with_env(&[("BT_DATABASE__URL", DATABASE), (var, value)], |_| {
                assert_eq!(load_serve().unwrap_err().to_string(), error);
                Ok(())
            });
        }
        with_env(
            &[
                ("BT_DATABASE__URL", DATABASE),
                ("BT_API__HEADER_READ_TIMEOUT", "750ms"),
                ("BT_API__MAX_CONNECTIONS", "3"),
            ],
            |_| {
                let api = load_serve().unwrap().api;
                assert_eq!(
                    (api.header_read_timeout, api.max_connections),
                    (Duration::from_millis(750), 3)
                );
                Ok(())
            },
        );
    }

    #[test]
    fn config_serve_refuses_timeouts_a_request_cannot_wait_out_and_0_requests() {
        for (vars, error) in [
            (
                vec![("BT_API__STATEMENT_TIMEOUT", "10s")],
                "api.statement_timeout is 10s, and api.request_timeout is 10s. It must be above 0 \
                 and below api.request_timeout, so that a database that fails answers 503 before \
                 the request answers 504",
            ),
            (
                vec![
                    ("BT_API__REQUEST_TIMEOUT", "1s"),
                    ("BT_API__STATEMENT_TIMEOUT", "500ms"),
                ],
                "api.acquire_timeout is 2s, and api.request_timeout is 1s. It must be above 0 and \
                 below api.request_timeout, so that a database that fails answers 503 before the \
                 request answers 504",
            ),
            (
                vec![("BT_API__ACQUIRE_TIMEOUT", "0s")],
                "api.acquire_timeout is 0s. It takes a time from 1ms to 10m, such as `30s`",
            ),
            (
                vec![("BT_API__MAX_CONCURRENT_REQUESTS", "0")],
                "api.max_concurrent_requests is 0. It takes a whole number from 1 to 100000",
            ),
        ] {
            let mut vars = vars;
            vars.push(("BT_DATABASE__URL", DATABASE));
            with_env(&vars, |_| {
                assert_eq!(load_serve().unwrap_err().to_string(), error);
                Ok(())
            });
        }
    }

    #[test]
    fn config_serve_reads_its_timeouts_and_the_shutdown_deadline() {
        let vars = [
            ("BT_DATABASE__URL", DATABASE),
            ("BT_API__REQUEST_TIMEOUT", "20s"),
            ("BT_API__STATEMENT_TIMEOUT", "8s"),
            ("BT_API__ACQUIRE_TIMEOUT", "3s"),
            ("BT_SHUTDOWN_TIMEOUT", "45s"),
        ];
        with_env(&vars, |_| {
            let serve = load_serve().unwrap();
            let pool = serve.api.pool(7);
            assert_eq!(serve.api.request_timeout, Duration::from_secs(20));
            assert_eq!(
                (
                    pool.max_connections,
                    pool.statement_timeout,
                    pool.acquire_timeout
                ),
                (7, Duration::from_secs(8), Duration::from_secs(3))
            );
            assert_eq!(serve.shutdown_timeout, Duration::from_secs(45));
            Ok(())
        });
    }

    /// A first run binds the API and both metrics listeners to loopback only. A deployment
    /// names another address.
    #[test]
    fn config_binds_every_listener_to_loopback_unless_told_otherwise() {
        let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
        with_env(&vars, |jail| {
            let serve = load_serve().unwrap();
            let ingest = load::<Ingest>().unwrap();
            for addr in [
                serve.api.listen_addr,
                serve.telemetry.metrics_addr,
                ingest.telemetry.metrics_addr,
            ] {
                assert!(addr.ip().is_loopback(), "{addr}");
            }

            jail.set_env("BT_API__LISTEN_ADDR", "0.0.0.0:8080");
            assert_eq!(
                load_serve().unwrap().api.listen_addr,
                SocketAddr::from(([0, 0, 0, 0], 8080))
            );
            Ok(())
        });
    }

    #[test]
    fn config_serve_metrics_default_is_overridden_by_file_and_environment() {
        let serve_default = SocketAddr::from(([127, 0, 0, 1], 9101));
        let ingest_default = SocketAddr::from(([127, 0, 0, 1], 9100));
        with_env(
            &[("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)],
            |jail| {
                assert_eq!(load_serve().unwrap().telemetry.metrics_addr, serve_default);
                assert_eq!(
                    load::<Ingest>().unwrap().telemetry.metrics_addr,
                    ingest_default
                );

                jail.create_file("c.toml", "[telemetry]\nmetrics_addr = \"127.0.0.1:19101\"")?;
                jail.set_env("BT_CONFIG", "c.toml");
                let from_file = load_serve().unwrap().telemetry;
                assert_eq!(
                    from_file.metrics_addr,
                    SocketAddr::from(([127, 0, 0, 1], 19101))
                );

                jail.set_env("BT_TELEMETRY__METRICS_ADDR", "127.0.0.1:19102");
                let from_env = load_serve().unwrap().telemetry;
                assert_eq!(
                    from_env.metrics_addr,
                    SocketAddr::from(([127, 0, 0, 1], 19102))
                );
                Ok(())
            },
        );
    }

    #[test]
    fn config_serve_keeps_the_other_telemetry_defaults_when_one_key_is_set() {
        with_env(
            &[
                ("BT_DATABASE__URL", DATABASE),
                ("BT_TELEMETRY__LOG_FORMAT", "pretty"),
            ],
            |_| {
                let telemetry = load_serve().unwrap().telemetry;
                assert_eq!(telemetry.log_format, bt_telemetry::LogFormat::Pretty);
                assert_eq!(telemetry.metrics_addr, SERVE_METRICS_ADDR);
                Ok(())
            },
        );
    }

    #[test]
    fn config_layers_override_in_order() {
        with_env(
            &[("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)],
            |jail| {
                jail.create_file(
                    "c.toml",
                    "shutdown_timeout = \"7s\"\n[ingest]\nacquire_timeout = \"3s\"\nchannel_capacity = 9",
                )?;
                jail.set_env("BT_CONFIG", "c.toml");
                jail.set_env("BT_INGEST__CHANNEL_CAPACITY", "11");
                let ingest = load::<Ingest>().unwrap();
                assert_eq!(ingest.shutdown_timeout, Duration::from_secs(7));
                assert_eq!(ingest.ingest.pool().acquire_timeout, Duration::from_secs(3));
                assert_eq!(ingest.ingest.channel_capacity().get(), 11);
                assert_eq!(ingest.ingest.pool().max_connections, 10);
                Ok(())
            },
        );
    }

    #[test]
    fn config_node_calls_and_commits_each_have_their_own_retry_time() {
        let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
        let retry_for = || {
            let ingest = load::<Ingest>().unwrap();
            let node = ingest.chain.limits().retry.give_up_after;
            (node, ingest.ingest.commit_retry().give_up_after)
        };
        let minutes = |n: u64| Duration::from_secs(60 * n);
        with_env(&vars, |jail| {
            assert_eq!(retry_for(), (minutes(10), minutes(2)));

            jail.set_env("BT_CHAIN__RPC_RETRY_FOR", "30m");
            assert_eq!(retry_for(), (minutes(30), minutes(2)));

            jail.set_env("BT_INGEST__COMMIT_RETRY_FOR", "5m");
            assert_eq!(retry_for(), (minutes(30), minutes(5)));
            Ok(())
        });
    }

    #[test]
    fn config_rejects_the_removed_count_of_retries_and_names_its_replacement() {
        let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
        with_env(&vars, |jail| {
            jail.set_env("BT_CHAIN__RPC_MAX_RETRIES", "8");
            let from_env = load::<Ingest>().unwrap_err().to_string();
            assert!(
                from_env.contains("chain.rpc_max_retries was removed"),
                "{from_env}"
            );
            assert!(from_env.contains("Set chain.rpc_retry_for"), "{from_env}");
            Ok(())
        });
        with_env(&vars, |jail| {
            jail.create_file("c.toml", "[chain]\nrpc_max_retries = 8")?;
            jail.set_env("BT_CONFIG", "c.toml");
            let from_file = load::<Node>().unwrap_err().to_string();
            assert!(
                from_file.contains("chain.rpc_max_retries was removed"),
                "{from_file}"
            );
            Ok(())
        });
    }

    #[test]
    fn config_modes_come_from_the_ingest_keys() {
        let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
        let modes = || load::<Ingest>().unwrap().ingest.modes();
        with_env(&vars, |jail| {
            assert_eq!(modes(), JobModes::default());

            jail.set_env("BT_INGEST__BACKFILL__CONCURRENCY", "6");
            jail.set_env("BT_INGEST__BACKFILL__BATCH_BLOCKS", "50");
            jail.set_env("BT_INGEST__BACKFILL__BATCH_MAX_WAIT", "2s");
            jail.set_env("BT_INGEST__LIVE__CONCURRENCY", "3");
            jail.set_env("BT_INGEST__LIVE__BATCH_BLOCKS", "2");
            let count = |n| NonZeroUsize::new(n).unwrap();
            let set = JobModes {
                backfill: ModeSettings {
                    concurrency: count(6),
                    batch: BatchSettings {
                        blocks: count(50),
                        max_wait: Duration::from_secs(2),
                    },
                },
                live: ModeSettings {
                    concurrency: count(3),
                    batch: BatchSettings {
                        blocks: count(2),
                        max_wait: Duration::ZERO,
                    },
                },
            };
            assert_eq!(modes(), set);
            Ok(())
        });
    }

    #[test]
    fn config_baskets_concurrency_caps_the_snapshots_read_at_once() {
        let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
        let reads = || load::<Ingest>().map(|ingest| ingest.jobs.basket_reads().get());
        with_env(&vars, |jail| {
            assert_eq!(reads().unwrap(), 2);

            jail.set_env("BT_JOBS__BASKETS__CONCURRENCY", "1");
            assert_eq!(reads().unwrap(), 1);

            jail.set_env("BT_JOBS__BASKETS__CONCURRENCY", "0");
            assert_eq!(
                reads().unwrap_err().to_string(),
                "jobs.baskets.concurrency is 0. It takes a whole number from 1 to 64"
            );
            Ok(())
        });
    }

    const INGEST_VARS: [(&str, &str); 2] =
        [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];

    fn jobs() -> Result<JobsConfig, String> {
        load::<Ingest>()
            .map(|ingest| ingest.jobs)
            .map_err(|err| err.to_string())
    }

    fn started(start: &str) -> JobSettings {
        JobSettings {
            start: start.parse().unwrap(),
            enabled: true,
        }
    }

    #[test]
    fn config_each_job_starts_where_it_did_before_the_setting_existed() {
        with_env(&INGEST_VARS, |_| {
            let jobs = jobs().unwrap();
            assert_eq!(jobs.prices, started("window:2d"));
            assert_eq!(jobs.validators, started("head"));
            assert_eq!(jobs.epochs, started("window:31d"));
            assert_eq!(jobs.baskets, started("window:31d"));
            assert_eq!(jobs.identities, started("head"));
            assert_eq!(jobs.enabled().map(|(_, enabled)| enabled), [true; 5]);
            Ok(())
        });
    }

    #[test]
    fn config_a_job_start_takes_each_of_the_four_forms() {
        with_env(&INGEST_VARS, |jail| {
            for (text, start) in [
                ("head", Start::Head),
                ("full", Start::Full),
                ("block:9490000", Start::Block(BlockNumber::new(9_490_000))),
                (
                    "window:36h",
                    Start::Window(Duration::from_secs(36 * 60 * 60)),
                ),
            ] {
                jail.set_env("BT_JOBS__EPOCHS__START", text);
                assert_eq!(jobs().unwrap().epochs.start, start, "{text}");
            }
            Ok(())
        });
        with_env(&INGEST_VARS, |jail| {
            jail.create_file("c.toml", "[jobs.baskets]\nstart = \"block:9260000\"")?;
            jail.set_env("BT_CONFIG", "c.toml");
            let from_file = jobs().unwrap();
            assert_eq!(from_file.baskets, started("block:9260000"));
            assert_eq!(from_file.epochs, started("window:31d"));
            Ok(())
        });
    }

    #[test]
    fn config_a_start_that_is_no_start_names_the_key_and_the_forms() {
        with_env(&INGEST_VARS, |jail| {
            for (text, reason) in [
                (
                    "latest",
                    "jobs.prices.start: `latest` is not `head`, `block:<number>`, \
                     `window:<duration>`, or `full`",
                ),
                (
                    "2d",
                    "jobs.prices.start: `2d` is not `head`, `block:<number>`, \
                     `window:<duration>`, or `full`",
                ),
                (
                    "window:2 days",
                    "jobs.prices.start: `2 days` is not a duration such as `31d`, `36h`, `90m`, \
                     or `45s`",
                ),
                (
                    "window:0s",
                    "jobs.prices.start: a window of no time is the start `head`",
                ),
                (
                    "block:x",
                    "jobs.prices.start: `x` is not a block number, as in `block:9490000`",
                ),
                (
                    "block:4920349",
                    "jobs.prices.start is `block:4920349`: no job reads below block 4920350, \
                     the first dTAO block. Use `full`",
                ),
            ] {
                jail.set_env("BT_JOBS__PRICES__START", text);
                let err = jobs().unwrap_err();
                assert!(err.starts_with(reason), "{text}: {err}");
            }
            Ok(())
        });
    }

    #[test]
    fn config_a_snapshot_job_takes_only_the_start_head() {
        with_env(&INGEST_VARS, |jail| {
            for (var, name) in [
                ("BT_JOBS__VALIDATORS__START", "validators"),
                ("BT_JOBS__IDENTITIES__START", "identities"),
            ] {
                jail.set_env(var, "head");
                assert_eq!(jobs().unwrap().validators.start, Start::Head);
                for start in ["full", "window:2d", "block:9490000"] {
                    jail.set_env(var, start);
                    let err = jobs().unwrap_err();
                    let reason = format!(
                        "jobs.{name}.start is `{start}`: the job keeps only its newest \
                         snapshot, so its start is always `head`"
                    );
                    assert!(err.starts_with(&reason), "{err}");
                }
                jail.set_env(var, "head");
            }
            Ok(())
        });
    }

    #[test]
    fn config_a_job_is_enabled_unless_its_key_says_no() {
        with_env(&INGEST_VARS, |jail| {
            jail.set_env("BT_JOBS__BASKETS__ENABLED", "false");
            jail.set_env("BT_JOBS__EPOCHS__START", "head");
            let jobs = jobs().unwrap();
            assert_eq!(
                jobs.enabled(),
                [
                    (JobName::Prices, true),
                    (JobName::Validators, true),
                    (JobName::Epochs, true),
                    (JobName::Baskets, false),
                    (JobName::Identities, true),
                ]
            );
            assert_eq!(jobs.baskets.start, started("window:31d").start);
            assert_eq!(jobs.epochs, started("head"));
            assert_eq!(jobs.basket_reads().get(), 2);
            Ok(())
        });
    }

    #[test]
    fn config_rejects_the_two_removed_thresholds_of_a_job_behind() {
        for var in ["BT_INGEST__LIVE_THRESHOLD", "BT_API__MAX_LAG_BLOCKS"] {
            with_env(&INGEST_VARS, |jail| {
                jail.set_env(var, "20");
                let err = jobs().unwrap_err();
                assert!(
                    err.ends_with(
                        "was removed. A job is behind when it is more than 50 blocks below the \
                         head, one rule for its settings and for /readyz, and no key sets it"
                    ),
                    "{err}"
                );
                Ok(())
            });
        }
    }

    #[test]
    fn config_rejects_the_removed_prices_history_and_names_its_replacement() {
        with_env(&INGEST_VARS, |jail| {
            jail.set_env("BT_JOBS__PRICES__HISTORY", "2d");
            assert_eq!(
                jobs().unwrap_err(),
                "jobs.prices.history was removed. Set jobs.prices.start in its place: \
                 `window:2d` for a history of `2d`, and `full` as before"
            );
            Ok(())
        });
        with_env(&INGEST_VARS, |jail| {
            jail.create_file("c.toml", "[jobs.prices]\nhistory = \"full\"")?;
            jail.set_env("BT_CONFIG", "c.toml");
            let from_file = jobs().unwrap_err();
            assert!(
                from_file.starts_with("jobs.prices.history was removed"),
                "{from_file}"
            );
            Ok(())
        });
    }

    #[test]
    fn config_names_a_missing_file() {
        with_env(&[("BT_CONFIG", "absent.toml")], |_| {
            let err = load::<Db>().unwrap_err().to_string();
            assert!(err.contains("BT_CONFIG"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn config_default_file_matches_the_compiled_defaults() {
        let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
        with_env(&vars, |_| {
            let compiled = extract::<Ingest>(Figment::new(), "").unwrap();
            let documented = extract::<Ingest>(Figment::new(), DEFAULT_FILE).unwrap();
            assert_eq!(debug(&documented), debug(&compiled));

            let compiled = extract::<Serve>(Figment::new(), "").unwrap();
            let documented = extract::<Serve>(Figment::new(), DEFAULT_FILE).unwrap();
            assert_eq!(debug(&documented), debug(&compiled));
            Ok(())
        });
    }

    #[test]
    fn config_default_file_differing_from_the_compiled_default_is_detected() {
        let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
        with_env(&vars, |_| {
            let changed =
                DEFAULT_FILE.replace("rpc_max_per_second = 120", "rpc_max_per_second = 121");
            assert_ne!(changed, DEFAULT_FILE);
            let compiled = extract::<Ingest>(Figment::new(), "").unwrap();
            let documented = extract::<Ingest>(Figment::new(), &changed).unwrap();
            assert_ne!(debug(&documented), debug(&compiled));
            Ok(())
        });
    }

    /// Each value `takes` accepts at its ends, and each just outside them.
    fn ends(takes: Takes) -> Option<([String; 2], Vec<String>)> {
        let ms = Duration::from_millis(1);
        let shown = |t: Duration| humantime_serde::re::humantime::format_duration(t).to_string();
        match takes {
            Takes::Typed => None,
            Takes::Count(min, max) => {
                let outside = min.checked_sub(1).into_iter().chain([max + 1]);
                Some((
                    [min.to_string(), max.to_string()],
                    outside.map(|n| n.to_string()).collect(),
                ))
            }
            Takes::Time(min, max) => {
                let outside = min
                    .checked_sub(ms)
                    .into_iter()
                    .chain([max + Duration::from_secs(1)]);
                Some(([shown(min), shown(max)], outside.map(shown).collect()))
            }
        }
    }

    #[test]
    fn config_every_key_is_known_and_each_count_and_time_is_held_to_its_range() {
        let file: Dict = Figment::from(Toml::string(DEFAULT_FILE)).extract().unwrap();
        let mut in_file = Vec::new();
        flatten("", &file, &mut in_file);
        let mut known: Vec<&str> = in_file.iter().map(|(key, _)| key.as_str()).collect();
        known.extend(SECRETS);
        known.push("telemetry.otlp_endpoint");
        known.sort_unstable();
        let mut listed: Vec<&str> = KEYS.iter().map(|(key, _)| *key).collect();
        listed.sort_unstable();
        assert_eq!(listed, known);

        for (key, takes) in KEYS {
            let Some((inside, outside)) = ends(takes) else {
                continue;
            };
            for value in inside {
                with_env(&[(&variable(key), &value)], |_| {
                    let loaded = extract::<Dict>(Figment::new(), DEFAULT_FILE);
                    assert!(loaded.is_ok(), "{key} = {value}: {loaded:?}");
                    Ok(())
                });
            }
            for value in outside {
                with_env(&[(&variable(key), &value)], |_| {
                    let err = extract::<Dict>(Figment::new(), DEFAULT_FILE)
                        .unwrap_err()
                        .to_string();
                    let named = format!("{key} is {value}. It takes ");
                    assert!(err.starts_with(&named), "{err}");
                    Ok(())
                });
            }
        }
    }

    #[test]
    fn config_an_unknown_key_names_where_it_came_from_and_the_key_it_is_nearest() {
        with_env(&INGEST_VARS, |jail| {
            jail.set_env("BT_INGEST__CHANEL_CAPACITY", "9");
            assert_eq!(
                load::<Db>().unwrap_err().to_string(),
                "ingest.chanel_capacity, from the variable BT_INGEST__CHANEL_CAPACITY, is not a \
                 setting. Did you mean ingest.channel_capacity?"
            );
            Ok(())
        });
        with_env(&INGEST_VARS, |jail| {
            jail.create_file("c.toml", "[telemetry]\nformat = \"pretty\"")?;
            jail.set_env("BT_CONFIG", "c.toml");
            let path = jail.directory().join("c.toml");
            assert_eq!(
                load::<Ingest>().unwrap_err().to_string(),
                format!(
                    "telemetry.format, in {}, is not a setting. Did you mean \
                     telemetry.log_format?",
                    path.display()
                )
            );
            Ok(())
        });
    }

    /// `eval "$(scripts/test-db.sh)"` leaves both variables in the shell.
    #[test]
    fn config_loads_beside_the_variables_of_the_test_server_and_still_refuses_a_misspelt_one() {
        let test_server = |jail: &mut Jail| {
            jail.set_env(
                "BT_TEST_DATABASE_URL",
                "postgres://postgres:postgres@127.0.0.1:55999/postgres",
            );
            jail.set_env("BT_TEST_DB_NAME", "bt-test-db");
        };
        with_env(&INGEST_VARS, |jail| {
            test_server(jail);
            let ingest = load::<Ingest>().unwrap();
            assert_eq!(ingest.database.exposed_url(), DATABASE);
            Ok(())
        });
        with_env(&INGEST_VARS, |jail| {
            test_server(jail);
            jail.set_env("BT_TEST_DATABASE_ULR", "postgres://127.0.0.1/postgres");
            assert_eq!(
                load::<Ingest>().unwrap_err().to_string(),
                "test_database_ulr, from the variable BT_TEST_DATABASE_ULR, is not a setting"
            );
            Ok(())
        });
    }

    #[test]
    fn config_a_count_or_a_time_that_does_not_parse_names_its_key() {
        for (var, value, error) in [
            (
                "BT_INGEST__CHANNEL_CAPACITY",
                "many",
                "ingest.channel_capacity is many. It takes a whole number from 1 to 65536",
            ),
            (
                "BT_CHAIN__RPC_TIMEOUT",
                "90",
                "chain.rpc_timeout is 90. It takes a time from 1s to 1h, such as `30s`",
            ),
            (
                "BT_SHUTDOWN_TIMEOUT",
                "0s",
                "shutdown_timeout is 0s. It takes a time from 1s to 1h, such as `30s`",
            ),
        ] {
            with_env(&INGEST_VARS, |jail| {
                jail.set_env(var, value);
                assert_eq!(load::<Ingest>().unwrap_err().to_string(), error);
                Ok(())
            });
        }
    }
}

//! The `chain`, `database` and `ingest` sections.

use bt_chain::{
    DEFAULT_IN_FLIGHT, DEFAULT_PER_SECOND, DEFAULT_RETRY_FOR, DEFAULT_TIMEOUT, RetryPolicy,
    RpcLimits,
};
use bt_ingest::{
    BatchSettings, DEFAULT_CHANNEL_CAPACITY, DEFAULT_COMMIT_RETRY_FOR, JobModes, ModeSettings,
    commit_policy,
};
use bt_store::PoolSettings;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use std::fmt;
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;
use url::Url;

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

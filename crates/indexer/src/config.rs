//! The configuration of the `bt-indexer` binary.
//!
//! Four layers merge, and a later one overrides an earlier one: the defaults compiled into the
//! crates, `config/default.toml`, the file named by `BT_CONFIG`, and the `BT_` variables, where
//! `__` separates levels. A command that differs in a default, as `serve` does in its metrics
//! address, sets that default between `config/default.toml` and the `BT_CONFIG` file. Each
//! command loads only the sections it reads, so `serve` starts with no node URL. The node URLs
//! and the database URL are secrets, which no `Debug` output or load error shows.

use bt_api::ApiConfig;
use bt_chain::{
    DEFAULT_IN_FLIGHT, DEFAULT_PER_SECOND, DEFAULT_RETRY_FOR, DEFAULT_TIMEOUT, RetryPolicy,
    RpcLimits,
};
use bt_domain::History;
use bt_ingest::{
    BasketsJob, BatchSettings, DEFAULT_CHANNEL_CAPACITY, DEFAULT_COMMIT_RETRY_FOR,
    DEFAULT_SHUTDOWN_TIMEOUT, Job, JobModes, ModeSettings, PricesJob, commit_policy,
};
use bt_store::PoolSettings;
use bt_telemetry::TelemetryConfig;
use figment::Figment;
use figment::providers::{Env, Format, Serialized, Toml};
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

const SERVE_METRICS_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 9101);

/// The `chain.*` settings.
#[derive(Debug, Deserialize)]
pub struct ChainConfig {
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
    pub fn exposed_urls(&self) -> Vec<String> {
        self.urls
            .0
            .iter()
            .map(|url| url.expose_secret().to_owned())
            .collect()
    }

    /// The limits every node call passes. A call that keeps failing with a retryable error is
    /// made again until it has gone `chain.rpc_retry_for` without a success.
    pub fn limits(&self) -> RpcLimits {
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
pub struct DatabaseConfig {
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
    pub fn exposed_url(&self) -> &str {
        self.url.expose_secret()
    }
}

/// The `ingest.*` settings.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct IngestConfig {
    db_max_connections: NonZeroU32,
    #[serde(with = "humantime_serde")]
    acquire_timeout: Duration,
    #[serde(with = "humantime_serde")]
    statement_timeout: Duration,
    #[serde(with = "humantime_serde")]
    commit_retry_for: Duration,
    channel_capacity: NonZeroUsize,
    live_threshold: u32,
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
            live_threshold: JobModes::default().live_threshold,
            backfill: BackfillConfig::default(),
            live: LiveConfig::default(),
        }
    }
}

impl IngestConfig {
    /// How the ingest pool connects.
    pub fn pool(&self) -> PoolSettings {
        PoolSettings {
            max_connections: self.db_max_connections.get(),
            acquire_timeout: self.acquire_timeout,
            statement_timeout: self.statement_timeout,
            ..PoolSettings::ingest()
        }
    }

    /// How a writer makes a failed commit again: until the commit has gone
    /// `ingest.commit_retry_for` without a success.
    pub fn commit_retry(&self) -> RetryPolicy {
        commit_policy(self.commit_retry_for)
    }

    /// Blocks in the channel from a job's reads to its writer.
    pub fn channel_capacity(&self) -> NonZeroUsize {
        self.channel_capacity
    }

    /// What every job reads and commits with in each mode.
    pub fn modes(&self) -> JobModes {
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
            live_threshold: self.live_threshold,
        }
    }
}

/// The `jobs.*` settings.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct JobsConfig {
    prices: PricesConfig,
    baskets: BasketsConfig,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct BasketsConfig {
    concurrency: NonZeroUsize,
}

impl Default for BasketsConfig {
    fn default() -> Self {
        BasketsConfig {
            concurrency: BasketsJob::DEFAULT_CONCURRENCY,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct PricesConfig {
    #[serde(deserialize_with = "history")]
    history: History,
}

impl Default for PricesConfig {
    fn default() -> Self {
        PricesConfig {
            history: PricesJob::default().history(),
        }
    }
}

fn history<'de, D: Deserializer<'de>>(deserializer: D) -> Result<History, D::Error> {
    let text = String::deserialize(deserializer)?;
    if text == "full" {
        return Ok(History::Full);
    }
    humantime_serde::re::humantime::parse_duration(&text)
        .map(History::Window)
        .map_err(|_| de::Error::custom("is not `full` or a duration such as `2d`"))
}

impl JobsConfig {
    /// The `prices` job, with its history.
    pub fn prices(&self) -> PricesJob {
        PricesJob::new(self.prices.history)
    }

    /// The most snapshots the `baskets` job reads at once, `jobs.baskets.concurrency`.
    pub fn basket_reads(&self) -> NonZeroUsize {
        self.baskets.concurrency
    }
}

/// What a command that only calls the node reads.
#[derive(Debug, Deserialize)]
pub struct Node {
    /// The node and its limits.
    pub chain: ChainConfig,
}

/// What a command that only uses the database reads.
#[derive(Debug, Deserialize)]
pub struct Db {
    /// The database URL.
    pub database: DatabaseConfig,
}

/// What `ingest` reads.
#[derive(Debug, Deserialize)]
pub struct Ingest {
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
pub struct Serve {
    /// The database URL.
    pub database: DatabaseConfig,
    /// The listen address and the limits of the API.
    #[serde(default)]
    pub api: ApiConfig,
    /// Logs, spans, and metrics. Its `metrics_addr` defaults to `0.0.0.0:9101`.
    #[serde(default)]
    pub telemetry: TelemetryConfig,
}

const SECRETS: [&str; 2] = ["chain.urls", "database.url"];

/// Keys that no longer exist, each with the key that took its place. A value for one is an
/// error, so a setting is never dropped without a message.
const REMOVED: [(&str, &str); 1] = [("chain.rpc_max_retries", "chain.rpc_retry_for")];

/// Loads the sections `T` reads, and fails with the key's name for a missing or invalid value.
/// A secret in a file is an error, because secrets come only from the environment.
pub fn load<T: DeserializeOwned>() -> Result<T, Box<figment::Error>> {
    extract(Figment::new(), DEFAULT_FILE)
}

/// Loads `Serve`, whose default for `telemetry.metrics_addr` is 9101.
pub fn load_serve() -> Result<Serve, Box<figment::Error>> {
    let defaults = Figment::from(Serialized::default(
        "telemetry.metrics_addr",
        SERVE_METRICS_ADDR,
    ));
    extract(defaults, DEFAULT_FILE)
}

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
    let layers = layers.merge(Env::prefixed("BT_").split("__").ignore(&["config"]));
    if let Some((removed, replacement)) = REMOVED.iter().find(|(key, _)| layers.contains(key)) {
        let message = format!(
            "{removed} was removed. A call is now retried for a time, not for a count of \
             attempts. Set {replacement} to that time, such as `10m`"
        );
        return Err(Box::new(figment::Error::from(message)));
    }
    layers.extract().map_err(Box::new)
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
mod tests {
    use super::*;
    use figment::Jail;

    const NODE: &str = "wss://example.invalid:443";
    const DATABASE: &str = "postgres://bt:pw@127.0.0.1:5432/bt";

    fn with_env(vars: &[(&str, &str)], body: impl FnOnce(&mut Jail) -> figment::error::Result<()>) {
        Jail::expect_with(|jail| {
            jail.clear_env();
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
            &[("BT_CHAIN__URLS", node), ("BT_DATABASE__URL", database)],
            |_| {
                let ingest = load::<Ingest>().unwrap();
                for part in ["s3cr3t", "example.invalid", "127.0.0.1:5432"] {
                    assert!(!debug(&ingest).contains(part), "{part}");
                }
                assert_eq!(ingest.chain.exposed_urls(), [node]);
                assert_eq!(ingest.database.exposed_url(), database);
                let serve = load_serve().unwrap();
                assert!(!debug(&serve).contains("s3cr3t"));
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
            assert_eq!(load_serve().unwrap().database.exposed_url(), DATABASE);
            Ok(())
        });
    }

    #[test]
    fn config_serve_metrics_default_is_overridden_by_file_and_environment() {
        let serve_default = SocketAddr::from(([0, 0, 0, 0], 9101));
        let ingest_default = SocketAddr::from(([0, 0, 0, 0], 9100));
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

            jail.set_env("BT_INGEST__LIVE_THRESHOLD", "7");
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
                live_threshold: 7,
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
            let err = reads().unwrap_err().to_string();
            assert!(err.contains("JOBS.BASKETS.CONCURRENCY"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn config_prices_history_is_a_window_or_full() {
        let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
        let history = || load::<Ingest>().map(|ingest| ingest.jobs.prices().history());
        with_env(&vars, |jail| {
            let two_days = Duration::from_secs(2 * 24 * 60 * 60);
            assert_eq!(history().unwrap(), History::Window(two_days));

            jail.set_env("BT_JOBS__PRICES__HISTORY", "full");
            assert_eq!(history().unwrap(), History::Full);

            jail.set_env("BT_JOBS__PRICES__HISTORY", "36h");
            let a_day_and_a_half = Duration::from_secs(36 * 60 * 60);
            assert_eq!(history().unwrap(), History::Window(a_day_and_a_half));

            jail.set_env("BT_JOBS__PRICES__HISTORY", "latest");
            let err = history().unwrap_err().to_string();
            assert!(err.contains("JOBS.PRICES.HISTORY"), "{err}");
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
}

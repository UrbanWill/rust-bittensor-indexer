//! The configuration of the `bt-indexer` binary.
//!
//! Four layers merge, and a later one overrides an earlier one: the defaults compiled into the
//! crates, `config/default.toml`, the file named by `BT_CONFIG`, and the `BT_` variables, where
//! `__` separates levels. A command that differs in a default, as `serve` does in its metrics
//! address, sets that default between `config/default.toml` and the `BT_CONFIG` file. Each
//! command loads only the sections it reads, so `serve` starts with no node URL. The node URLs
//! and the database URL are secrets, which no `Debug` output or load error shows.

use bt_api::ApiConfig;
use bt_chain::{DEFAULT_IN_FLIGHT, DEFAULT_PER_SECOND, DEFAULT_TIMEOUT, RetryPolicy, RpcLimits};
use bt_domain::History;
use bt_ingest::{
    DEFAULT_CHANNEL_CAPACITY, DEFAULT_CONCURRENCY, DEFAULT_SHUTDOWN_TIMEOUT, Job, PricesJob,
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

/// `config/default.toml`, embedded so the binary needs no file next to it.
const DEFAULT_FILE: &str = include_str!("../../../config/default.toml");

/// The default of `telemetry.metrics_addr` for `serve`, which runs beside `ingest`.
const SERVE_METRICS_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 9101);

/// The `chain.*` settings.
#[derive(Debug, Deserialize)]
pub struct ChainConfig {
    /// The archive node URLs, `chain.urls`. Each carries the node's key. The client uses the
    /// first one.
    urls: Urls,
    /// `chain.rpc_max_per_second`.
    #[serde(default = "default_per_second")]
    rpc_max_per_second: NonZeroU32,
    /// `chain.rpc_max_in_flight`.
    #[serde(default = "default_in_flight")]
    rpc_max_in_flight: NonZeroUsize,
    /// `chain.rpc_timeout`.
    #[serde(with = "humantime_serde", default = "default_timeout")]
    rpc_timeout: Duration,
    /// `chain.rpc_max_retries`.
    #[serde(default = "default_retries")]
    rpc_max_retries: NonZeroU32,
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

fn default_retries() -> NonZeroU32 {
    RetryPolicy::default().attempts
}

impl ChainConfig {
    /// The node URLs, with their keys. Pass them to the client and nowhere else.
    pub fn exposed_urls(&self) -> Vec<String> {
        self.urls
            .0
            .iter()
            .map(|url| url.expose_secret().to_owned())
            .collect()
    }

    /// The limits every node call passes.
    pub fn limits(&self) -> RpcLimits {
        let retry = RetryPolicy {
            attempts: self.rpc_max_retries,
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

/// The node URLs. At least one, each a valid `Url`, kept as a secret.
#[derive(Debug)]
struct Urls(Vec<SecretString>);

impl<'de> Deserialize<'de> for Urls {
    /// Reads one string, split on commas, or a list of strings.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UrlsVisitor;

        impl<'de> Visitor<'de> for UrlsVisitor {
            type Value = Urls;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a URL, a comma separated string of URLs, or a list of URLs")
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

/// Validates each item as a `Url`. An error names the item's place and never its text.
fn urls<'a, E: de::Error>(items: impl Iterator<Item = &'a str>) -> Result<Urls, E> {
    let mut valid = Vec::new();
    for (place, item) in items.map(str::trim).filter(|s| !s.is_empty()).enumerate() {
        Url::parse(item).map_err(|_| E::custom(format!("URL {} is not valid", place + 1)))?;
        valid.push(SecretString::from(item));
    }
    if valid.is_empty() {
        return Err(E::custom("holds no URL"));
    }

    Ok(Urls(valid))
}

/// The `database.*` settings.
#[derive(Debug, Deserialize)]
pub struct DatabaseConfig {
    /// The PostgreSQL URL, `database.url`. It carries the password.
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
    /// `ingest.db_max_connections`.
    db_max_connections: NonZeroU32,
    /// `ingest.acquire_timeout`.
    #[serde(with = "humantime_serde")]
    acquire_timeout: Duration,
    /// `ingest.statement_timeout`.
    #[serde(with = "humantime_serde")]
    statement_timeout: Duration,
    /// `ingest.channel_capacity`.
    channel_capacity: NonZeroUsize,
    /// `ingest.backfill.*`.
    backfill: BackfillConfig,
}

/// The `ingest.backfill.*` settings.
#[derive(Debug, Deserialize)]
#[serde(default)]
struct BackfillConfig {
    /// `ingest.backfill.concurrency`.
    concurrency: NonZeroUsize,
}

impl Default for BackfillConfig {
    fn default() -> Self {
        BackfillConfig {
            concurrency: DEFAULT_CONCURRENCY,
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
            channel_capacity: DEFAULT_CHANNEL_CAPACITY,
            backfill: BackfillConfig::default(),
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
        }
    }

    /// Blocks in the channel from a job's reads to its writer.
    pub fn channel_capacity(&self) -> NonZeroUsize {
        self.channel_capacity
    }

    /// Blocks a job reads at once.
    pub fn concurrency(&self) -> NonZeroUsize {
        self.backfill.concurrency
    }
}

/// The `jobs.*` settings.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct JobsConfig {
    /// `jobs.prices.*`.
    prices: PricesConfig,
}

/// The `jobs.prices.*` settings.
#[derive(Debug, Deserialize)]
#[serde(default)]
struct PricesConfig {
    /// `jobs.prices.history`.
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

/// Reads `full`, or the length of a window such as `2d`.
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

/// Loads the sections `T` reads, and fails with the key's name for a missing or invalid value.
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
    layers
        .merge(Env::prefixed("BT_").split("__").ignore(&["config"]))
        .extract()
        .map_err(Box::new)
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
    fn config_url_list_loads() {
        let two = format!("{NODE},wss://second.invalid:443");
        with_env(&[("BT_CHAIN__URLS", two.as_str())], |_| {
            let node = load::<Node>().unwrap();
            assert_eq!(
                node.chain.exposed_urls(),
                [NODE, "wss://second.invalid:443"]
            );
            Ok(())
        });
        with_env(&[], |jail| {
            jail.create_file(
                "chain.toml",
                r#"chain.urls = ["wss://a.invalid", "wss://b.invalid"]"#,
            )?;
            jail.set_env("BT_CONFIG", "chain.toml");
            let node = load::<Node>().unwrap();
            assert_eq!(
                node.chain.exposed_urls(),
                ["wss://a.invalid", "wss://b.invalid"]
            );
            Ok(())
        });
    }

    #[test]
    fn config_debug_shows_no_secret() {
        let node = "wss://example.invalid:443/?apikey=s3cr3t";
        let database = "postgres://bt:s3cr3t@127.0.0.1:5432/bt";
        with_env(
            &[("BT_CHAIN__URLS", node), ("BT_DATABASE__URL", database)],
            |_| {
                let ingest = load::<Ingest>().unwrap();
                assert!(!debug(&ingest).contains("s3cr3t"));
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

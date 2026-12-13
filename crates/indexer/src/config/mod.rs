//! The configuration of the `bt-indexer` binary.
//!
//! Four layers merge, and a later one overrides an earlier one: the defaults compiled into the
//! crates, `config/default.toml`, the file named by `BT_CONFIG`, and the `BT_` variables, where
//! `__` separates levels. A command that differs in a default, as `serve` does in its metrics
//! address, sets that default between `config/default.toml` and the `BT_CONFIG` file. Each
//! command loads only the sections it reads, so `serve` starts with no node URL. The node URLs
//! and the database URLs are secrets, which no `Debug` output or load error shows.

mod jobs;
mod keys;
mod sections;
#[cfg(test)]
#[allow(clippy::result_large_err)]
mod tests;

pub(crate) use jobs::{JobSettings, JobsConfig};
pub(crate) use sections::{ChainConfig, DatabaseConfig, IngestConfig, ReadDatabaseConfig};

use bt_api::ApiConfig;
use bt_ingest::DEFAULT_SHUTDOWN_TIMEOUT;
use bt_telemetry::TelemetryConfig;
use figment::Figment;
use figment::providers::{Env, Format, Serialized, Toml};
use keys::{REMOVED, SECRETS, check_keys};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::env;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

/// Why the settings do not load. It names the key, and never shows a secret.
pub(crate) type ConfigError = Box<figment::Error>;

const DEFAULT_FILE: &str = include_str!("../../../../config/default.toml");

const SERVE_METRICS_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9101);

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

/// Loads the sections `T` reads, and fails with the key's name for a missing or invalid value.
/// A secret in a file is an error, because secrets come only from the environment.
pub(crate) fn load<T: DeserializeOwned>() -> Result<T, ConfigError> {
    extract(Figment::new(), DEFAULT_FILE)
}

/// Loads `Serve`, whose default for `telemetry.metrics_addr` is 9101. Fails when
/// `api.max_concurrent_requests` admits more requests than `api.db_max_connections` serves.
pub(crate) fn load_serve() -> Result<Serve, ConfigError> {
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
) -> Result<T, ConfigError> {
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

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

pub(crate) type ConfigError = Box<figment::Error>;

const DEFAULT_FILE: &str = include_str!("../../../../config/default.toml");

const SERVE_METRICS_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9101);

#[derive(Debug, Deserialize)]
pub(crate) struct Node {
    pub chain: ChainConfig,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Db {
    pub database: DatabaseConfig,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReadDb {
    pub database: ReadDatabaseConfig,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Ingest {
    pub chain: ChainConfig,
    pub database: DatabaseConfig,
    #[serde(default)]
    pub ingest: IngestConfig,
    #[serde(default)]
    pub jobs: JobsConfig,
    #[serde(default)]
    pub telemetry: TelemetryConfig,
    #[serde(with = "humantime_serde", default = "default_shutdown_timeout")]
    pub shutdown_timeout: Duration,
}

fn default_shutdown_timeout() -> Duration {
    DEFAULT_SHUTDOWN_TIMEOUT
}

#[derive(Debug, Deserialize)]
pub(crate) struct Serve {
    pub database: ReadDatabaseConfig,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub telemetry: TelemetryConfig,
    #[serde(with = "humantime_serde", default = "default_shutdown_timeout")]
    pub shutdown_timeout: Duration,
}

pub(crate) fn load<T: DeserializeOwned>() -> Result<T, ConfigError> {
    extract(Figment::new(), DEFAULT_FILE)
}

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

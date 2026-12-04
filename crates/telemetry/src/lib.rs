//! Sets up the process's logs, spans, and metrics. Only the binary calls `init`. Library crates
//! write through the `tracing` and `metrics` macros and install nothing.

use metrics_exporter_prometheus::{BuildError, PrometheusBuilder};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::{ExporterBuildError, SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::SdkTracerProvider;
use std::env;
use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, fmt};

/// The filter when `RUST_LOG` is not set: `debug` for the workspace's crates, whose targets all
/// start with `bt_`, `warn` for `sqlx`, which logs every query at `info`, and `info` for the rest.
const DEFAULT_FILTER: &str = "info,bt_=debug,sqlx=warn";

/// The service name the exported spans carry.
const SERVICE: &str = "bt-indexer";

/// How log lines are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogFormat {
    /// Readable, colored lines, for development.
    Pretty,
    /// One JSON object per line with one key per field, for production.
    #[default]
    Json,
}

/// The `telemetry.*` settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetryConfig {
    /// How log lines are written, `telemetry.log_format`.
    pub log_format: LogFormat,
    /// The OpenTelemetry collector that receives spans over OTLP/gRPC, `telemetry.otlp_endpoint`.
    /// With none, spans appear only in the logs.
    pub otlp_endpoint: Option<String>,
    /// Where `/metrics` is served, `telemetry.metrics_addr`.
    pub metrics_addr: SocketAddr,
}

impl Default for TelemetryConfig {
    /// JSON lines, no span export, and metrics on `0.0.0.0:9100`, the port of `ingest`. `serve`
    /// sets `metrics_addr` to `0.0.0.0:9101`, so both processes run on one host.
    fn default() -> Self {
        TelemetryConfig {
            log_format: LogFormat::Json,
            otlp_endpoint: None,
            metrics_addr: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 9100)),
        }
    }
}

/// Why `init` failed.
#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    /// The log filter or the subscriber could not be set up, such as for a `RUST_LOG` that does
    /// not parse, or a subscriber that is already installed.
    #[error("cannot set up the logs")]
    Subscriber(#[source] Box<dyn Error + Send + Sync>),
    /// The metrics exporter could not listen on its address, such as one another process holds.
    #[error("cannot serve metrics on {addr}")]
    Exporter {
        /// The address it tried.
        addr: SocketAddr,
        /// Why it failed.
        #[source]
        source: BuildError,
    },
    /// The OTLP span exporter could not be built.
    #[error("cannot set up the OTLP span export")]
    Otlp(#[source] ExporterBuildError),
}

/// Keeps the span export running. Dropping it sends the spans still buffered and stops the
/// export, so the binary holds it until it exits.
#[must_use = "dropping the guard stops the span export"]
pub struct Guard {
    provider: Option<SdkTracerProvider>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(provider) = self.provider.take()
            && let Err(err) = provider.shutdown()
        {
            tracing::warn!(%err, "the span export did not flush");
        }
    }
}

/// Serves the metrics on `config.metrics_addr`, and installs the subscriber that writes logs in
/// `config.log_format`, filtered by `RUST_LOG`, and sends spans to `config.otlp_endpoint` when it
/// is set. Call it once, at the start of a subcommand that runs, from within the Tokio runtime.
///
/// The metrics listener is bound first, so a taken port fails before anything is installed.
pub fn init(config: &TelemetryConfig) -> Result<Guard, TelemetryError> {
    PrometheusBuilder::new()
        .with_http_listener(config.metrics_addr)
        .install()
        .map_err(|source| TelemetryError::Exporter {
            addr: config.metrics_addr,
            source,
        })?;

    let filter = match env::var("RUST_LOG") {
        Ok(directives) => EnvFilter::try_new(directives)
            .map_err(|err| TelemetryError::Subscriber(Box::new(err)))?,
        Err(_) => EnvFilter::new(DEFAULT_FILTER),
    };
    let provider = config
        .otlp_endpoint
        .as_deref()
        .map(tracer_provider)
        .transpose()?;
    let spans = provider
        .as_ref()
        .map(|provider| tracing_opentelemetry::layer().with_tracer(provider.tracer(SERVICE)));
    let lines = match config.log_format {
        LogFormat::Pretty => fmt::layer().boxed(),
        LogFormat::Json => fmt::layer().json().flatten_event(true).boxed(),
    };
    tracing_subscriber::registry()
        .with(filter)
        .with(spans)
        .with(lines)
        .try_init()
        .map_err(|err| TelemetryError::Subscriber(Box::new(err)))?;

    Ok(Guard { provider })
}

/// A provider that batches spans and sends them to `endpoint` over OTLP/gRPC.
fn tracer_provider(endpoint: &str) -> Result<SdkTracerProvider, TelemetryError> {
    let exporter = SpanExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .build()
        .map_err(TelemetryError::Otlp)?;

    Ok(SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(Resource::builder().with_service_name(SERVICE).build())
        .build())
}

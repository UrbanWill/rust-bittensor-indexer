//! Sets up the process's logs, spans, and metrics. Only the binary calls `init`. Library crates
//! write through the `tracing` and `metrics` macros and install nothing.

use metrics_exporter_prometheus::{BuildError, Matcher, PrometheusBuilder};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::{ExporterBuildError, SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::SdkTracerProvider;
use serde::Deserialize;
use std::env;
use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, fmt};

/// The filter when `RUST_LOG` is not set. It also decides which spans reach the OTLP export.
/// `RUST_LOG=info,bt_=debug` turns on the `debug` lines of the workspace's crates, whose targets
/// all start with `bt_`.
const DEFAULT_FILTER: &str = "info";

/// The log targets of the libraries that connect to the node. At `debug` the first two write the
/// node URL, which carries the node's key, and `rustls` writes the node's host.
const NODE_CLIENT_TARGETS: [&str; 3] = [
    "subxt-reconnecting-rpc-client",
    "jsonrpsee-client",
    "rustls",
];

const SERVICE: &str = "bt-indexer";

/// The upper bounds, in seconds, of the buckets of every histogram whose name ends in
/// `_seconds`. A histogram with no buckets set is exported as a summary, whose quantiles cannot
/// be summed across labels or instances, and which has no `_bucket` series for an alert to read.
/// The bounds reach `chain.rpc_timeout` (90 s) and the 10-minute retry of a node call.
const SECONDS_BUCKETS: [f64; 11] = [
    0.005, 0.025, 0.1, 0.5, 1.0, 2.5, 10.0, 30.0, 90.0, 300.0, 600.0,
];

/// The upper bounds of the buckets of `bt_batch_rows`, the rows one batch writes to a table.
const BATCH_ROWS_BUCKETS: [f64; 7] = [0.0, 10.0, 100.0, 1_000.0, 10_000.0, 100_000.0, 1_000_000.0];

/// How log lines are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Readable, colored lines, for development.
    Pretty,
    /// One JSON object per line with one key per field, for production.
    #[default]
    Json,
}

/// The `telemetry.*` settings. A key that is missing takes its default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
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
    /// JSON lines, no span export, and metrics on `127.0.0.1:9100`, which no other host reaches.
    fn default() -> Self {
        TelemetryConfig {
            log_format: LogFormat::Json,
            otlp_endpoint: None,
            metrics_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 9100)),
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
/// is set. No `RUST_LOG` turns on the `debug` lines of the libraries that connect to the node,
/// because they carry the node URL or its host. Call it once, at the start of a subcommand that runs, from within the Tokio runtime.
///
/// The metrics listener is bound first, so a taken port fails before anything is installed.
pub fn init(config: &TelemetryConfig) -> Result<Guard, TelemetryError> {
    exporter()
        .and_then(|exporter| exporter.with_http_listener(config.metrics_addr).install())
        .map_err(|source| TelemetryError::Exporter {
            addr: config.metrics_addr,
            source,
        })?;

    let filter = log_filter(env::var("RUST_LOG").ok().as_deref())?;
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
        .with(node_client_cap())
        .with(spans)
        .with(lines)
        .try_init()
        .map_err(|err| TelemetryError::Subscriber(Box::new(err)))?;

    Ok(Guard { provider })
}

/// The exporter that `init` installs, with the buckets of every histogram set.
pub fn exporter() -> Result<PrometheusBuilder, BuildError> {
    PrometheusBuilder::new()
        .set_buckets_for_metric(Matcher::Suffix("_seconds".to_owned()), &SECONDS_BUCKETS)?
        .set_buckets_for_metric(
            Matcher::Full("bt_batch_rows".to_owned()),
            &BATCH_ROWS_BUCKETS,
        )
}

/// The filter of `rust_log`, or `DEFAULT_FILTER` when it is not set.
fn log_filter(rust_log: Option<&str>) -> Result<EnvFilter, TelemetryError> {
    EnvFilter::try_new(rust_log.unwrap_or(DEFAULT_FILTER))
        .map_err(|err| TelemetryError::Subscriber(Box::new(err)))
}

/// Holds `NODE_CLIENT_TARGETS` at `info` and lets every other line through. It is a filter of its
/// own, beside the one from `RUST_LOG`, because a line is written only when both allow it, and
/// so no directive in `RUST_LOG` can turn those lines back on.
fn node_client_cap() -> Targets {
    NODE_CLIENT_TARGETS.into_iter().fold(
        Targets::new().with_default(LevelFilter::TRACE),
        |cap, target| cap.with_target(target, LevelFilter::INFO),
    )
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing::{Event, Level, Subscriber};
    use tracing_subscriber::layer::Context;

    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<(String, Level)>>>);

    impl<S: Subscriber> Layer<S> for Written {
        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            let meta = event.metadata();
            let mut written = self.0.lock().unwrap();
            written.push((meta.target().to_owned(), *meta.level()));
        }
    }

    #[test]
    fn every_seconds_histogram_and_the_batch_rows_are_exported_with_buckets() {
        let recorder = exporter().unwrap().build_recorder();
        metrics::with_local_recorder(&recorder, || {
            metrics::histogram!("bt_http_request_seconds", "route" => "/v1/subnets").record(0.02);
            metrics::histogram!("bt_rpc_request_seconds", "method" => "state_call").record(45.0);
            metrics::histogram!("bt_rpc_permit_wait_seconds", "worker" => "prices").record(0.0);
            metrics::histogram!("bt_batch_rows", "table" => "subnet_price").record(64.0);
        });

        let rendered = recorder.handle().render();

        for line in [
            "# TYPE bt_http_request_seconds histogram",
            r#"bt_http_request_seconds_bucket{route="/v1/subnets",le="0.005"} 0"#,
            r#"bt_http_request_seconds_bucket{route="/v1/subnets",le="0.025"} 1"#,
            r#"bt_http_request_seconds_bucket{route="/v1/subnets",le="+Inf"} 1"#,
            "# TYPE bt_rpc_request_seconds histogram",
            r#"bt_rpc_request_seconds_bucket{method="state_call",le="30"} 0"#,
            r#"bt_rpc_request_seconds_bucket{method="state_call",le="90"} 1"#,
            "# TYPE bt_rpc_permit_wait_seconds histogram",
            r#"bt_rpc_permit_wait_seconds_bucket{worker="prices",le="0.005"} 1"#,
            "# TYPE bt_batch_rows histogram",
            r#"bt_batch_rows_bucket{table="subnet_price",le="10"} 0"#,
            r#"bt_batch_rows_bucket{table="subnet_price",le="100"} 1"#,
        ] {
            assert!(rendered.contains(line), "{line}\n{rendered}");
        }
        assert!(!rendered.contains("summary"), "{rendered}");
    }

    fn written_under(filter: EnvFilter) -> Vec<(String, Level)> {
        let written = Written::default();
        let subscriber = tracing_subscriber::registry()
            .with(filter)
            .with(written.clone());
        // With a second dispatcher alive, tracing asks each one whether a callsite is on,
        // instead of keeping what the other test's filter answered first.
        let _second = tracing::Dispatch::new(tracing_subscriber::registry());
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(target: "bt_ingest::writer", "committed a batch");
            tracing::info!(target: "bt_ingest::writer", "progress");
            tracing::debug!(target: "sqlx::query", "SELECT 1");
            tracing::warn!(target: "sqlx::query", "slow statement");
        });
        let written = written.0.lock().unwrap();
        written.clone()
    }

    #[test]
    fn with_no_rust_log_the_workspace_writes_info_and_above() {
        assert_eq!(
            written_under(log_filter(None).unwrap()),
            [
                ("bt_ingest::writer".to_owned(), Level::INFO),
                ("sqlx::query".to_owned(), Level::WARN),
            ]
        );
    }

    #[test]
    fn rust_log_can_turn_on_the_debug_lines_of_the_workspace() {
        assert_eq!(
            written_under(log_filter(Some("info,bt_=debug")).unwrap()),
            [
                ("bt_ingest::writer".to_owned(), Level::DEBUG),
                ("bt_ingest::writer".to_owned(), Level::INFO),
                ("sqlx::query".to_owned(), Level::WARN),
            ]
        );
    }

    #[test]
    fn rust_log_cannot_turn_on_the_lines_that_carry_the_node_url() {
        let written = Written::default();
        let rust_log = "trace,jsonrpsee-client=trace,jsonrpsee-client[{message}]=debug";
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::try_new(rust_log).unwrap())
            .with(node_client_cap())
            .with(written.clone());

        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(target: "subxt-reconnecting-rpc-client", "Connection to wss://node/key was closed");
            tracing::debug!(target: "jsonrpsee-client", "Connecting to target: wss://node/key");
            tracing::debug!(target: "rustls::client::hs", "No cached session for node");
            tracing::warn!(target: "jsonrpsee-client", "set nodelay failed");
            tracing::trace!(target: "bt_chain", "a line of ours");
        });

        let written = written.0.lock().unwrap();
        assert_eq!(
            *written,
            [
                ("jsonrpsee-client".to_owned(), Level::WARN),
                ("bt_chain".to_owned(), Level::TRACE)
            ]
        );
    }
}

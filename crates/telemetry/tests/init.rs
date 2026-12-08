#![allow(clippy::unwrap_used)]
//! `init` installs process-wide state, so its test runs in a binary of its own.

use bt_telemetry::{TelemetryConfig, TelemetryError, init};
use std::net::TcpListener;

#[test]
fn init_names_the_metrics_address_it_cannot_listen_on() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = TelemetryConfig {
        metrics_addr: taken.local_addr().unwrap(),
        ..TelemetryConfig::default()
    };

    let err = init(&config).err().unwrap();

    assert!(matches!(err, TelemetryError::Exporter { .. }), "{err:?}");
    assert_eq!(
        err.to_string(),
        format!("cannot serve metrics on {}", config.metrics_addr)
    );
}

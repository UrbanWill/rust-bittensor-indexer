#![allow(clippy::unwrap_used)]
//! `init` installs process-wide state, so its tests run in a binary of their own. Only one of
//! them may install it.

use bt_telemetry::{TelemetryConfig, TelemetryError, init};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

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

#[test]
fn a_scrape_reads_the_node_and_http_latencies_as_histograms_with_buckets() {
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let config = TelemetryConfig {
        metrics_addr: free,
        ..TelemetryConfig::default()
    };
    let _guard = init(&config).unwrap();
    metrics::histogram!("bt_rpc_request_seconds", "worker" => "prices", "method" => "state_call")
        .record(0.3);
    metrics::histogram!("bt_http_request_seconds", "route" => "/v1/subnets", "method" => "GET")
        .record(0.02);

    let mut scrape = TcpStream::connect(free).unwrap();
    scrape
        .write_all(b"GET /metrics HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut body = String::new();
    scrape.read_to_string(&mut body).unwrap();

    for line in [
        "# TYPE bt_rpc_request_seconds histogram",
        r#"bt_rpc_request_seconds_bucket{worker="prices",method="state_call",le="0.1"} 0"#,
        r#"bt_rpc_request_seconds_bucket{worker="prices",method="state_call",le="0.5"} 1"#,
        "# TYPE bt_http_request_seconds histogram",
        r#"bt_http_request_seconds_bucket{route="/v1/subnets",method="GET",le="0.025"} 1"#,
    ] {
        assert!(body.contains(line), "{line}\n{body}");
    }
    assert!(!body.contains("summary"), "{body}");
}

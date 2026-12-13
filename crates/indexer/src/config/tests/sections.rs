use super::*;
use bt_ingest::{BatchSettings, JobModes, ModeSettings};
use std::num::NonZeroUsize;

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

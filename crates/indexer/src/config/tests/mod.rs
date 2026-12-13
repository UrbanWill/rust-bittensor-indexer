use super::*;
use bt_domain::BlockNumber;
use figment::Jail;
use std::fmt;

mod jobs;
mod keys;
mod sections;

const NODE: &str = "wss://example.invalid:443";
const DATABASE: &str = "postgres://bt:pw@127.0.0.1:5432/bt";
const READ: &str = "postgres://bt_reader:pw@127.0.0.1:5432/bt";

/// Runs `body` with `vars` and no other variable, but `BT_DATABASE__READ_URL` at `READ`
/// when `vars` does not set it.
fn with_env(vars: &[(&str, &str)], body: impl FnOnce(&mut Jail) -> figment::error::Result<()>) {
    Jail::expect_with(|jail| {
        jail.clear_env();
        jail.set_env("BT_DATABASE__READ_URL", READ);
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
        (
            r#"database.read_url = "postgres://bt:s3cr3t@db.invalid/bt""#,
            "database.read_url",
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
        &[
            ("BT_CHAIN__URLS", node),
            ("BT_DATABASE__URL", database),
            ("BT_DATABASE__READ_URL", database),
        ],
        |_| {
            let ingest = load::<Ingest>().unwrap();
            for part in ["s3cr3t", "example.invalid", "127.0.0.1:5432"] {
                assert!(!debug(&ingest).contains(part), "{part}");
            }
            assert_eq!(ingest.chain.exposed_urls(), [node]);
            assert_eq!(ingest.database.exposed_url(), database);
            let serve = load_serve().unwrap();
            assert!(!debug(&serve).contains("s3cr3t"));
            assert_eq!(serve.database.exposed_read_url(), database);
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
fn config_serve_metrics_default_is_overridden_by_file_and_environment() {
    let serve_default = SocketAddr::from(([127, 0, 0, 1], 9101));
    let ingest_default = SocketAddr::from(([127, 0, 0, 1], 9100));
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

const INGEST_VARS: [(&str, &str); 2] = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];

fn jobs() -> Result<JobsConfig, String> {
    load::<Ingest>()
        .map(|ingest| ingest.jobs)
        .map_err(|err| err.to_string())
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
        let changed = DEFAULT_FILE.replace("rpc_max_per_second = 120", "rpc_max_per_second = 121");
        assert_ne!(changed, DEFAULT_FILE);
        let compiled = extract::<Ingest>(Figment::new(), "").unwrap();
        let documented = extract::<Ingest>(Figment::new(), &changed).unwrap();
        assert_ne!(debug(&documented), debug(&compiled));
        Ok(())
    });
}

/// `eval "$(scripts/test-db.sh)"` leaves both variables in the shell.
#[test]
fn config_loads_beside_the_variables_of_the_test_server_and_still_refuses_a_misspelt_one() {
    let test_server = |jail: &mut Jail| {
        jail.set_env(
            "BT_TEST_DATABASE_URL",
            "postgres://postgres:postgres@127.0.0.1:55999/postgres",
        );
        jail.set_env("BT_TEST_DB_NAME", "bt-test-db");
    };
    with_env(&INGEST_VARS, |jail| {
        test_server(jail);
        let ingest = load::<Ingest>().unwrap();
        assert_eq!(ingest.database.exposed_url(), DATABASE);
        Ok(())
    });
    with_env(&INGEST_VARS, |jail| {
        test_server(jail);
        jail.set_env("BT_TEST_DATABASE_ULR", "postgres://127.0.0.1/postgres");
        assert_eq!(
            load::<Ingest>().unwrap_err().to_string(),
            "test_database_ulr, from the variable BT_TEST_DATABASE_ULR, is not a setting"
        );
        Ok(())
    });
}

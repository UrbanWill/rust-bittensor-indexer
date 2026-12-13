use super::*;
use crate::config::keys::{KEYS, Takes, flatten, variable};
use figment::value::Dict;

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
fn config_rejects_the_two_removed_thresholds_of_a_job_behind() {
    for var in ["BT_INGEST__LIVE_THRESHOLD", "BT_API__MAX_LAG_BLOCKS"] {
        with_env(&INGEST_VARS, |jail| {
            jail.set_env(var, "20");
            let err = jobs().unwrap_err();
            assert!(
                err.ends_with(
                    "was removed. A job is behind when it is more than 50 blocks below the \
                     head, one rule for its settings and for /readyz, and no key sets it"
                ),
                "{err}"
            );
            Ok(())
        });
    }
}

#[test]
fn config_rejects_the_removed_prices_history_and_names_its_replacement() {
    with_env(&INGEST_VARS, |jail| {
        jail.set_env("BT_JOBS__PRICES__HISTORY", "2d");
        assert_eq!(
            jobs().unwrap_err(),
            "jobs.prices.history was removed. Set jobs.prices.start in its place: \
             `window:2d` for a history of `2d`, and `full` as before"
        );
        Ok(())
    });
    with_env(&INGEST_VARS, |jail| {
        jail.create_file("c.toml", "[jobs.prices]\nhistory = \"full\"")?;
        jail.set_env("BT_CONFIG", "c.toml");
        let from_file = jobs().unwrap_err();
        assert!(
            from_file.starts_with("jobs.prices.history was removed"),
            "{from_file}"
        );
        Ok(())
    });
}

/// Each value `takes` accepts at its ends, and each just outside them.
fn ends(takes: Takes) -> Option<([String; 2], Vec<String>)> {
    let ms = Duration::from_millis(1);
    let shown = |t: Duration| humantime_serde::re::humantime::format_duration(t).to_string();
    match takes {
        Takes::Typed => None,
        Takes::Count(min, max) => {
            let outside = min.checked_sub(1).into_iter().chain([max + 1]);
            Some((
                [min.to_string(), max.to_string()],
                outside.map(|n| n.to_string()).collect(),
            ))
        }
        Takes::Time(min, max) => {
            let outside = min
                .checked_sub(ms)
                .into_iter()
                .chain([max + Duration::from_secs(1)]);
            Some(([shown(min), shown(max)], outside.map(shown).collect()))
        }
    }
}

#[test]
fn config_every_key_is_known_and_each_count_and_time_is_held_to_its_range() {
    let file: Dict = Figment::from(Toml::string(DEFAULT_FILE)).extract().unwrap();
    let mut in_file = Vec::new();
    flatten("", &file, &mut in_file);
    let mut known: Vec<&str> = in_file.iter().map(|(key, _)| key.as_str()).collect();
    known.extend(SECRETS);
    known.push("telemetry.otlp_endpoint");
    known.sort_unstable();
    let mut listed: Vec<&str> = KEYS.iter().map(|(key, _)| *key).collect();
    listed.sort_unstable();
    assert_eq!(listed, known);

    for (key, takes) in KEYS {
        let Some((inside, outside)) = ends(takes) else {
            continue;
        };
        for value in inside {
            with_env(&[(&variable(key), &value)], |_| {
                let loaded = extract::<Dict>(Figment::new(), DEFAULT_FILE);
                assert!(loaded.is_ok(), "{key} = {value}: {loaded:?}");
                Ok(())
            });
        }
        for value in outside {
            with_env(&[(&variable(key), &value)], |_| {
                let err = extract::<Dict>(Figment::new(), DEFAULT_FILE)
                    .unwrap_err()
                    .to_string();
                let named = format!("{key} is {value}. It takes ");
                assert!(err.starts_with(&named), "{err}");
                Ok(())
            });
        }
    }
}

#[test]
fn config_an_unknown_key_names_where_it_came_from_and_the_key_it_is_nearest() {
    with_env(&INGEST_VARS, |jail| {
        jail.set_env("BT_INGEST__CHANEL_CAPACITY", "9");
        assert_eq!(
            load::<Db>().unwrap_err().to_string(),
            "ingest.chanel_capacity, from the variable BT_INGEST__CHANEL_CAPACITY, is not a \
             setting. Did you mean ingest.channel_capacity?"
        );
        Ok(())
    });
    with_env(&INGEST_VARS, |jail| {
        jail.create_file("c.toml", "[telemetry]\nformat = \"pretty\"")?;
        jail.set_env("BT_CONFIG", "c.toml");
        let path = jail.directory().join("c.toml");
        assert_eq!(
            load::<Ingest>().unwrap_err().to_string(),
            format!(
                "telemetry.format, in {}, is not a setting. Did you mean \
                 telemetry.log_format?",
                path.display()
            )
        );
        Ok(())
    });
}

#[test]
fn config_a_count_or_a_time_that_does_not_parse_names_its_key() {
    for (var, value, error) in [
        (
            "BT_INGEST__CHANNEL_CAPACITY",
            "many",
            "ingest.channel_capacity is many. It takes a whole number from 1 to 65536",
        ),
        (
            "BT_CHAIN__RPC_TIMEOUT",
            "90",
            "chain.rpc_timeout is 90. It takes a time from 1s to 1h, such as `30s`",
        ),
        (
            "BT_SHUTDOWN_TIMEOUT",
            "0s",
            "shutdown_timeout is 0s. It takes a time from 1s to 1h, such as `30s`",
        ),
    ] {
        with_env(&INGEST_VARS, |jail| {
            jail.set_env(var, value);
            assert_eq!(load::<Ingest>().unwrap_err().to_string(), error);
            Ok(())
        });
    }
}

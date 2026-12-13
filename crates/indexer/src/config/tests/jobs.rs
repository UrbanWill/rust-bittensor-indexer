use super::*;
use bt_domain::{JobName, Start};

#[test]
fn config_baskets_concurrency_caps_the_snapshots_read_at_once() {
    let vars = [("BT_DATABASE__URL", DATABASE), ("BT_CHAIN__URLS", NODE)];
    let reads = || load::<Ingest>().map(|ingest| ingest.jobs.basket_reads().get());
    with_env(&vars, |jail| {
        assert_eq!(reads().unwrap(), 2);

        jail.set_env("BT_JOBS__BASKETS__CONCURRENCY", "1");
        assert_eq!(reads().unwrap(), 1);

        jail.set_env("BT_JOBS__BASKETS__CONCURRENCY", "0");
        assert_eq!(
            reads().unwrap_err().to_string(),
            "jobs.baskets.concurrency is 0. It takes a whole number from 1 to 64"
        );
        Ok(())
    });
}

fn started(start: &str) -> JobSettings {
    JobSettings {
        start: start.parse().unwrap(),
        enabled: true,
    }
}

#[test]
fn config_each_job_starts_where_it_did_before_the_setting_existed() {
    with_env(&INGEST_VARS, |_| {
        let jobs = jobs().unwrap();
        assert_eq!(jobs.prices, started("window:2d"));
        assert_eq!(jobs.validators, started("head"));
        assert_eq!(jobs.epochs, started("window:31d"));
        assert_eq!(jobs.baskets, started("window:31d"));
        assert_eq!(jobs.identities, started("head"));
        assert_eq!(jobs.enabled().map(|(_, enabled)| enabled), [true; 5]);
        Ok(())
    });
}

#[test]
fn config_a_job_start_takes_each_of_the_four_forms() {
    with_env(&INGEST_VARS, |jail| {
        for (text, start) in [
            ("head", Start::Head),
            ("full", Start::Full),
            ("block:9490000", Start::Block(BlockNumber::new(9_490_000))),
            (
                "window:36h",
                Start::Window(Duration::from_secs(36 * 60 * 60)),
            ),
        ] {
            jail.set_env("BT_JOBS__EPOCHS__START", text);
            assert_eq!(jobs().unwrap().epochs.start, start, "{text}");
        }
        Ok(())
    });
    with_env(&INGEST_VARS, |jail| {
        jail.create_file("c.toml", "[jobs.baskets]\nstart = \"block:9260000\"")?;
        jail.set_env("BT_CONFIG", "c.toml");
        let from_file = jobs().unwrap();
        assert_eq!(from_file.baskets, started("block:9260000"));
        assert_eq!(from_file.epochs, started("window:31d"));
        Ok(())
    });
}

#[test]
fn config_a_start_that_is_no_start_names_the_key_and_the_forms() {
    with_env(&INGEST_VARS, |jail| {
        for (text, reason) in [
            (
                "latest",
                "jobs.prices.start: `latest` is not `head`, `block:<number>`, \
                 `window:<duration>`, or `full`",
            ),
            (
                "2d",
                "jobs.prices.start: `2d` is not `head`, `block:<number>`, \
                 `window:<duration>`, or `full`",
            ),
            (
                "window:2 days",
                "jobs.prices.start: `2 days` is not a duration such as `31d`, `36h`, `90m`, \
                 or `45s`",
            ),
            (
                "window:0s",
                "jobs.prices.start: a window of no time is the start `head`",
            ),
            (
                "block:x",
                "jobs.prices.start: `x` is not a block number, as in `block:9490000`",
            ),
            (
                "block:4920349",
                "jobs.prices.start is `block:4920349`: no job reads below block 4920350, \
                 the first dTAO block. Use `full`",
            ),
        ] {
            jail.set_env("BT_JOBS__PRICES__START", text);
            let err = jobs().unwrap_err();
            assert!(err.starts_with(reason), "{text}: {err}");
        }
        Ok(())
    });
}

#[test]
fn config_a_snapshot_job_takes_only_the_start_head() {
    with_env(&INGEST_VARS, |jail| {
        for (var, name) in [
            ("BT_JOBS__VALIDATORS__START", "validators"),
            ("BT_JOBS__IDENTITIES__START", "identities"),
        ] {
            jail.set_env(var, "head");
            assert_eq!(jobs().unwrap().validators.start, Start::Head);
            for start in ["full", "window:2d", "block:9490000"] {
                jail.set_env(var, start);
                let err = jobs().unwrap_err();
                let reason = format!(
                    "jobs.{name}.start is `{start}`: the job keeps only its newest \
                     snapshot, so its start is always `head`"
                );
                assert!(err.starts_with(&reason), "{err}");
            }
            jail.set_env(var, "head");
        }
        Ok(())
    });
}

#[test]
fn config_a_job_is_enabled_unless_its_key_says_no() {
    with_env(&INGEST_VARS, |jail| {
        jail.set_env("BT_JOBS__BASKETS__ENABLED", "false");
        jail.set_env("BT_JOBS__EPOCHS__START", "head");
        let jobs = jobs().unwrap();
        assert_eq!(
            jobs.enabled(),
            [
                (JobName::Prices, true),
                (JobName::Validators, true),
                (JobName::Epochs, true),
                (JobName::Baskets, false),
                (JobName::Identities, true),
            ]
        );
        assert_eq!(jobs.baskets.start, started("window:31d").start);
        assert_eq!(jobs.epochs, started("head"));
        assert_eq!(jobs.basket_reads().get(), 2);
        Ok(())
    });
}

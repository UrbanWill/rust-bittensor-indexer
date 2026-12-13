//! Every key of every command: the ones that exist, with what each takes, the secrets, and the
//! removed ones.

use figment::value::{Dict, Value};
use figment::{Figment, Source};
use std::time::Duration;

pub(super) const SECRETS: [&str; 3] = ["chain.urls", "database.url", "database.read_url"];

/// Keys that no longer exist, each with what to set in its place. A value for one is an error,
/// so a setting is never dropped without a message.
pub(super) const REMOVED: [(&str, &str); 4] = [
    (
        "chain.rpc_max_retries",
        "A call is now retried for a time, not for a count of attempts. Set \
         chain.rpc_retry_for to that time, such as `10m`",
    ),
    (
        "ingest.live_threshold",
        "A job is behind when it is more than 50 blocks below the head, one rule for its \
         settings and for /readyz, and no key sets it",
    ),
    (
        "api.max_lag_blocks",
        "A job is behind when it is more than 50 blocks below the head, one rule for its \
         settings and for /readyz, and no key sets it",
    ),
    (
        "jobs.prices.history",
        "Set jobs.prices.start in its place: `window:2d` for a history of `2d`, and `full` as \
         before",
    ),
];

/// What a key takes.
#[derive(Clone, Copy, Debug)]
pub(super) enum Takes {
    /// A whole number from the first to the second, both included.
    Count(u64, u64),
    /// A duration such as `30s`, from the first to the second, both included.
    Time(Duration, Duration),
    /// A value whose own type checks it, such as an address, a URL, or a start.
    Typed,
}

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

const fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// Every key of every command, with what it takes. A key that is not here is an error, so a
/// misspelt key or `BT_` variable never falls back to the default without a message. A count or
/// a time outside its range is an error that names the key and the range.
pub(super) const KEYS: [(&str, Takes); 41] = [
    ("shutdown_timeout", Takes::Time(secs(1), secs(HOUR))),
    ("chain.urls", Takes::Typed),
    ("chain.rpc_max_per_second", Takes::Count(1, 100_000)),
    ("chain.rpc_max_in_flight", Takes::Count(1, 1_024)),
    ("chain.rpc_timeout", Takes::Time(secs(1), secs(HOUR))),
    ("chain.rpc_retry_for", Takes::Time(secs(1), secs(7 * DAY))),
    ("database.url", Takes::Typed),
    ("database.read_url", Takes::Typed),
    ("ingest.db_max_connections", Takes::Count(1, 1_000)),
    (
        "ingest.acquire_timeout",
        Takes::Time(millis(100), secs(10 * MINUTE)),
    ),
    ("ingest.statement_timeout", Takes::Time(secs(1), secs(DAY))),
    ("ingest.commit_retry_for", Takes::Time(secs(1), secs(DAY))),
    ("ingest.channel_capacity", Takes::Count(1, 65_536)),
    ("ingest.backfill.concurrency", Takes::Count(1, 256)),
    ("ingest.backfill.batch_blocks", Takes::Count(1, 100_000)),
    (
        "ingest.backfill.batch_max_wait",
        Takes::Time(secs(0), secs(10 * MINUTE)),
    ),
    ("ingest.live.concurrency", Takes::Count(1, 256)),
    ("ingest.live.batch_blocks", Takes::Count(1, 1_000)),
    ("jobs.prices.enabled", Takes::Typed),
    ("jobs.prices.start", Takes::Typed),
    ("jobs.validators.enabled", Takes::Typed),
    ("jobs.validators.start", Takes::Typed),
    ("jobs.epochs.enabled", Takes::Typed),
    ("jobs.epochs.start", Takes::Typed),
    ("jobs.baskets.enabled", Takes::Typed),
    ("jobs.baskets.start", Takes::Typed),
    ("jobs.baskets.concurrency", Takes::Count(1, 64)),
    ("jobs.identities.enabled", Takes::Typed),
    ("jobs.identities.start", Takes::Typed),
    ("api.listen_addr", Takes::Typed),
    ("api.db_max_connections", Takes::Count(1, 1_000)),
    ("api.max_concurrent_requests", Takes::Count(1, 100_000)),
    ("api.response_cache_bytes", Takes::Count(0, 64 << 30)),
    (
        "api.header_read_timeout",
        Takes::Time(millis(100), secs(10 * MINUTE)),
    ),
    ("api.max_connections", Takes::Count(1, 1_000_000)),
    (
        "api.request_timeout",
        Takes::Time(millis(100), secs(10 * MINUTE)),
    ),
    (
        "api.statement_timeout",
        Takes::Time(millis(1), secs(10 * MINUTE)),
    ),
    (
        "api.acquire_timeout",
        Takes::Time(millis(1), secs(10 * MINUTE)),
    ),
    ("telemetry.log_format", Takes::Typed),
    ("telemetry.metrics_addr", Takes::Typed),
    ("telemetry.otlp_endpoint", Takes::Typed),
];

/// Fails on the first key of `layers` that `KEYS` lacks, or whose count or time is out of its
/// range. The error names the key, and for an unknown key the known key nearest to it.
pub(super) fn check_keys(layers: &Figment) -> Result<(), String> {
    let tree: Dict = layers.extract().map_err(|err| err.to_string())?;
    let mut leaves = Vec::new();
    flatten("", &tree, &mut leaves);
    for (key, value) in leaves {
        let Some(&(_, takes)) = KEYS.iter().find(|(name, _)| *name == key) else {
            return Err(unknown(layers, &key));
        };
        check(&key, &value, takes)?;
    }
    Ok(())
}

/// Each leaf of `dict` with its dotted key.
pub(super) fn flatten(prefix: &str, dict: &Dict, leaves: &mut Vec<(String, Value)>) {
    for (name, value) in dict {
        let key = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        match value {
            Value::Dict(_, inner) => flatten(&key, inner, leaves),
            leaf => leaves.push((key, leaf.clone())),
        }
    }
}

fn unknown(layers: &Figment, key: &str) -> String {
    let source = layers.find_metadata(key).and_then(|md| md.source.as_ref());
    let named = match source {
        Some(Source::File(path)) => format!("{key}, in {}, is not a setting", path.display()),
        _ => format!(
            "{key}, from the variable {}, is not a setting",
            variable(key)
        ),
    };
    let nearest = KEYS
        .iter()
        .map(|(name, _)| (edit_distance(key, name), *name))
        .min()
        .filter(|(distance, _)| *distance <= (key.len() / 4).max(3));
    match nearest {
        Some((_, name)) => format!("{named}. Did you mean {name}?"),
        None => named,
    }
}

/// The `BT_` variable that sets `key`.
pub(super) fn variable(key: &str) -> String {
    format!("BT_{}", key.to_uppercase().replace('.', "__"))
}

/// A value as an error shows it: a string as it was set, and any other value as JSON.
fn shown(value: &Value) -> String {
    match value {
        Value::String(_, text) => text.clone(),
        Value::Num(..) => value
            .to_i128()
            .map(|n| n.to_string())
            .or_else(|| value.to_u128().map(|n| n.to_string()))
            .unwrap_or_else(|| "a number".to_owned()),
        _ => "not a number or a time".to_owned(),
    }
}

/// The edits of one character that turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.chars().count()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut next = Vec::with_capacity(row.len());
        next.push(i + 1);
        for ((cb, diagonal), above) in b.chars().zip(&row).zip(row.iter().skip(1)) {
            let left = next.last().copied().unwrap_or(i + 1);
            next.push(
                (above + 1)
                    .min(left + 1)
                    .min(diagonal + usize::from(ca != cb)),
            );
        }
        row = next;
    }
    row.last().copied().unwrap_or(0)
}

fn check(key: &str, value: &Value, takes: Takes) -> Result<(), String> {
    match takes {
        Takes::Typed => Ok(()),
        Takes::Count(min, max) => {
            let count = match value {
                Value::Num(..) => value
                    .to_u128()
                    .and_then(|n| u64::try_from(n).ok())
                    .or_else(|| value.to_i128().and_then(|n| u64::try_from(n).ok())),
                Value::String(_, text) => text.trim().parse().ok(),
                _ => None,
            };
            match count {
                Some(n) if (min..=max).contains(&n) => Ok(()),
                _ => Err(format!(
                    "{key} is {}. It takes a whole number from {min} to {max}",
                    shown(value)
                )),
            }
        }
        Takes::Time(min, max) => {
            let time = value
                .as_str()
                .and_then(|text| humantime_serde::re::humantime::parse_duration(text).ok());
            match time {
                Some(t) if (min..=max).contains(&t) => Ok(()),
                _ => Err(format!(
                    "{key} is {}. It takes a time from {} to {}, such as `30s`",
                    shown(value),
                    humantime_serde::re::humantime::format_duration(min),
                    humantime_serde::re::humantime::format_duration(max)
                )),
            }
        }
    }
}

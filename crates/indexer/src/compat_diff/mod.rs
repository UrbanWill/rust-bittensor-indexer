//! The `compat diff` subcommand: our answer of each compat route against the squid's, aligned to
//! the block the squid served.
//!
//! The squid's URL is the operator's secret. No output and no error names it, nor ours.

mod client;
mod compare;
mod deviation;
mod identities;
mod poll;
mod pools;
mod report;
mod snapshot;
mod stake;
mod validators;

pub use client::SecretUrl;

use crate::config;
use bt_domain::BlockNumber;
use bt_store::{PoolSettings, Store};
use chrono::Utc;
use clap::ValueEnum;
use client::{Api, RETRY_AFTER};
use compare::{Diff, Reply, compare_order, compare_rows};
use deviation::{Deviation, DeviationContext, Key, split_deviations};
use report::{render_json, render_text, total};
use serde_json::Value;
use snapshot::{POLL_EVERY, Skip};
use stake::StakeRoute;
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;
use tokio::time::Instant;
use url::Url;

/// A route `compat diff` compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum Route {
    /// `GET /pools`.
    Pools,
    /// `GET /validators`.
    Validators,
    /// `GET /v1/subnet-identities`.
    SubnetIdentities,
    /// `GET /subnets/{netuid}/validators`, for every subnet.
    SubnetValidators,
    /// `GET /validators/{hotkey}/subnets`, for a sample of hotkeys.
    ValidatorSubnets,
}

impl Route {
    /// The route's name in a report, which is also its value for `--route`.
    pub const fn name(self) -> &'static str {
        match self {
            Route::Pools => "pools",
            Route::Validators => "validators",
            Route::SubnetIdentities => "subnet_identities",
            Route::SubnetValidators => "subnet_validators",
            Route::ValidatorSubnets => "validator_subnets",
        }
    }
}

/// The block one route was compared at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// The block whose pools the squid served.
    Aligned(BlockNumber),
    /// No block of ours holds the squid's pools, or the squid gave none.
    Unaligned,
    /// The snapshot both sides served.
    Snapshot(BlockNumber),
    /// The snapshot both sides served, over several requests.
    Requests {
        /// The snapshot.
        snapshot: BlockNumber,
        /// How many requests each side was sent.
        requests: usize,
        /// The seed of the sample the requests name, for a route that samples.
        seed: Option<u64>,
    },
}

/// How one route's diff ended.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Both sides were compared.
    Compared {
        /// The block they were compared at.
        at: At,
        /// Every difference, in the order they are printed.
        diffs: Vec<Diff>,
        /// Every documented deviation, in the order they are printed.
        deviations: Vec<Deviation>,
    },
    /// The sides were not compared, which is neither clean nor a difference.
    Skipped(Skip),
}

/// What one route's diff found.
#[derive(Debug, PartialEq)]
pub struct RouteReport {
    /// The route.
    pub route: &'static str,
    /// How the diff ended.
    pub outcome: Outcome,
}

impl RouteReport {
    fn diffs(&self) -> &[Diff] {
        match &self.outcome {
            Outcome::Compared { diffs, .. } => diffs,
            Outcome::Skipped(_) => &[],
        }
    }

    fn deviations(&self) -> &[Deviation] {
        match &self.outcome {
            Outcome::Compared { deviations, .. } => deviations,
            Outcome::Skipped(_) => &[],
        }
    }

    fn skip(&self) -> Option<Skip> {
        match self.outcome {
            Outcome::Skipped(skip) => Some(skip),
            Outcome::Compared { .. } => None,
        }
    }

    fn block(&self) -> Option<BlockNumber> {
        match self.outcome {
            Outcome::Compared {
                at:
                    At::Aligned(block)
                    | At::Snapshot(block)
                    | At::Requests {
                        snapshot: block, ..
                    },
                ..
            } => Some(block),
            _ => None,
        }
    }

    fn requests(&self) -> Option<usize> {
        match self.outcome {
            Outcome::Compared {
                at: At::Requests { requests, .. },
                ..
            } => Some(requests),
            _ => None,
        }
    }
}

/// How one route's rows are compared.
pub struct Rows {
    /// The fields that name a row.
    pub key: &'static [&'static str],
    /// The fields tao-data-api keeps, and so the ones compared.
    pub keep: &'static [&'static str],
    /// Those of `keep` that hold an APY, compared within a tolerance.
    pub apy: &'static [&'static str],
    /// The field the rows are ordered by.
    pub sort: &'static str,
}

/// Our API and the squid's.
pub struct Sides {
    /// The API our `serve` runs.
    pub ours: Api,
    /// The squid's.
    pub squid: Api,
}

/// What both sides answered to one request.
pub struct Exchange {
    /// The request, as `netuid=5`. Empty for a route with one request.
    pub key: String,
    /// Our rows, or how we answered instead.
    pub ours: Result<Vec<Value>, Reply>,
    /// The squid's rows, or how it answered instead.
    pub theirs: Result<Vec<Value>, Reply>,
}

fn compare_exchanges(
    route: &'static str,
    exchanges: &[Exchange],
    rows: &Rows,
) -> (Vec<Diff>, Vec<Deviation>) {
    let (diffs, tied) = exchange_diffs(route, exchanges, rows);
    let ctx = DeviationContext {
        tied,
        ..DeviationContext::default()
    };

    split_deviations(diffs, &ctx)
}

/// Every difference of `exchanges`, documented or not, and each row that only traded places with
/// rows of equal sort value.
fn exchange_diffs(
    route: &'static str,
    exchanges: &[Exchange],
    rows: &Rows,
) -> (Vec<Diff>, BTreeSet<Key>) {
    let mut tied = BTreeSet::new();
    let mut diffs = Vec::new();
    for exchange in exchanges {
        let (ours, theirs) = match (&exchange.ours, &exchange.theirs) {
            (Ok(ours), Ok(theirs)) => (ours, theirs),
            (ours, theirs) => {
                let reply =
                    |side: &Result<_, Reply>| side.as_ref().err().cloned().unwrap_or(Reply::Rows);
                diffs.push(Diff::Status {
                    route,
                    key: exchange.key.clone(),
                    ours: reply(ours),
                    theirs: reply(theirs),
                });
                continue;
            }
        };
        diffs.extend(compare_rows(
            route, ours, theirs, rows.key, rows.keep, rows.apy,
        ));
        let (order, in_a_tie) = compare_order(route, ours, theirs, rows.key, rows.sort);
        diffs.extend(order);
        tied.extend(in_a_tie.into_iter().map(|key| (route, key)));
    }

    (diffs, tied)
}

/// Diffs `route`, or every route, against the squid at `squid`, our side read from the database
/// and from the API at `indexer`, and prints the result as text, or as one JSON line with
/// `json`. A snapshot route waits up to `wait`, counted from the start, for its window. `seed`
/// picks the random hotkeys of `/validators/{hotkey}/subnets`, and the clock picks them without
/// one. Exits with failure when any difference is found.
///
/// With `json`, an error is printed in the JSON line too, counted as a difference.
pub async fn run(
    squid: Url,
    indexer: Option<Url>,
    route: Option<Route>,
    wait: Duration,
    seed: Option<u64>,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let at = Utc::now();
    let run = Run {
        deadline: Instant::now() + wait,
        seed: seed.unwrap_or(at.timestamp_millis().unsigned_abs()),
        poll_every: POLL_EVERY,
    };
    let routes = route.map_or(Route::value_variants().to_vec(), |route| vec![route]);
    let reports = connect_and_diff(squid, indexer, &routes, run).await;

    let differences = if json {
        println!("{}", render_json(at, run.seed, &reports));
        reports.as_deref().map_or(1, total)
    } else {
        let reports = reports?;
        print!("{}", render_text(&reports));
        total(&reports)
    };

    Ok(if differences == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// What one run gives every route.
#[derive(Clone, Copy)]
pub struct Run {
    /// When a snapshot route stops waiting for its window.
    pub deadline: Instant,
    /// The seed of the hotkey sample.
    pub seed: u64,
    /// How long a route waits before it reads again what a job of ours has yet to commit.
    pub poll_every: Duration,
}

async fn connect_and_diff(
    squid: Url,
    indexer: Option<Url>,
    routes: &[Route],
    run: Run,
) -> anyhow::Result<Vec<RouteReport>> {
    let db = config::load::<config::Db>()?;
    let indexer = match indexer {
        Some(url) => url,
        None => local_url(config::load_serve()?.api.listen_addr)?,
    };
    let settings = PoolSettings {
        max_connections: 1,
        ..PoolSettings::ingest()
    };
    let store = Store::connect(db.database.exposed_url(), settings).await?;
    store.check_version().await?;
    let sides = Sides {
        ours: Api::new(indexer, RETRY_AFTER)?,
        squid: Api::new(squid, RETRY_AFTER)?,
    };

    diff(&store, &sides, routes, run).await
}

fn local_url(mut addr: SocketAddr) -> anyhow::Result<Url> {
    if addr.ip().is_unspecified() {
        addr.set_ip(match addr {
            SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
        });
    }

    Ok(Url::parse(&format!("http://{addr}/"))?)
}

async fn diff(
    store: &Store,
    sides: &Sides,
    routes: &[Route],
    run: Run,
) -> anyhow::Result<Vec<RouteReport>> {
    let deadline = run.deadline;
    let mut reports = Vec::with_capacity(routes.len());
    for route in routes {
        reports.push(match route {
            Route::Pools => pools::diff(store, &sides.squid, run.poll_every).await?,
            Route::Validators => snapshot::diff(store, sides, &validators::ROUTE, deadline).await?,
            Route::SubnetIdentities => {
                snapshot::diff(store, sides, &identities::ROUTE, deadline).await?
            }
            Route::SubnetValidators => {
                stake::diff(store, sides, StakeRoute::SubnetValidators, run).await?
            }
            Route::ValidatorSubnets => {
                stake::diff(store, sides, StakeRoute::ValidatorSubnets, run).await?
            }
        });
    }

    Ok(reports)
}

#[cfg(test)]
#[path = "../../../store/tests/support/mod.rs"]
mod db;

#[cfg(test)]
mod tests;

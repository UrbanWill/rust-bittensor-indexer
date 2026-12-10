//! `/subnets/{netuid}/validators` and `/validators/{hotkey}/subnets`, read from the `validators`
//! snapshot. Each route is many requests: one for every subnet, or one for each hotkey of a
//! sample.

use super::client::{Api, Body};
use super::compare::{Diff, Reply, row_key};
use super::deviation::{APY_FIELDS, DeviationContext, Key, WindowEdge};
use super::snapshot::in_window;
use super::{At, Exchange, Outcome, RouteReport, Rows, Run, Sides, compare, validators};
use bt_api::StakesOf;
use bt_domain::{
    BASKETS, Checkpoint, EPOCHS, Hotkey, NetUid, Timestamp, VALIDATORS, squid_sql_fails,
    window_start,
};
use bt_store::Store;
use chrono::{DateTime, TimeDelta, Utc};
use futures::StreamExt;
use rand::SeedableRng;
use rand::rngs::StdRng;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// How many requests are in flight at once, each sent to both sides.
const IN_FLIGHT: usize = 4;

/// How many of the highest ranked hotkeys are always asked for.
const TOP_HOTKEYS: usize = 50;

/// How many of the other hotkeys are drawn at random.
const RANDOM_HOTKEYS: usize = 50;

/// How far the squid's database clock may be from ours.
const CLOCK_SLACK: TimeDelta = TimeDelta::seconds(60);

/// A stake row is named by its subnet and its hotkey on both routes. Each route's rows hold one
/// of the two, and the request names the other.
const KEY: &[&str] = &["netuid", "hotkey"];

/// One of the two stake routes.
#[derive(Clone, Copy, Debug)]
pub enum StakeRoute {
    /// `GET /subnets/{netuid}/validators`, for every netuid of our `/pools` and for 0.
    SubnetValidators,
    /// `GET /validators/{hotkey}/subnets`, for the 50 highest ranked hotkeys of our
    /// `/validators` and 50 of the others.
    ValidatorSubnets,
}

impl StakeRoute {
    const fn name(self) -> &'static str {
        match self {
            StakeRoute::SubnetValidators => "subnet_validators",
            StakeRoute::ValidatorSubnets => "validator_subnets",
        }
    }

    /// Rows by subnet and hotkey, ordered by stake with ties in any order.
    const fn rows(self) -> Rows {
        Rows {
            key: KEY,
            keep: match self {
                // The keys of the `subnetValidator` schema in `tests/compat/tda-schemas.mjs`.
                StakeRoute::SubnetValidators => {
                    &["hotkey", "stake", "thirty_day_apy", "thirty_day_apy_gross"]
                }
                // The keys of its `validatorSubnet` schema.
                StakeRoute::ValidatorSubnets => {
                    &["netuid", "stake", "thirty_day_apy", "thirty_day_apy_gross"]
                }
            },
            apy: APY_FIELDS,
            sort: "stake",
        }
    }

    /// The requests of the route, in the order they are reported. `Err` is how our `/validators`
    /// answered when it gave no hotkeys to sample.
    async fn requests(
        self,
        store: &Store,
        ours: &Api,
        seed: u64,
    ) -> anyhow::Result<Result<Vec<Request>, Reply>> {
        match self {
            StakeRoute::SubnetValidators => {
                let pools = store.pools_at_tip().await?;
                let netuids: BTreeSet<NetUid> = pools
                    .iter()
                    .flat_map(|pools| &pools.rows)
                    .map(|(pool, _)| pool.netuid)
                    .chain([NetUid::ROOT])
                    .collect();

                Ok(Ok(netuids.into_iter().map(Request::subnet).collect()))
            }
            StakeRoute::ValidatorSubnets => {
                let route = &validators::ROUTE;
                let ranked = match ours.rows(route.path, route.body).await {
                    Ok(rows) => rows,
                    Err(reply) => return Ok(Err(reply)),
                };
                let hotkey = |row: &Value| Hotkey::from_ss58(row.get("hotkey")?.as_str()?);
                let Some(ranked) = ranked.iter().map(hotkey).collect::<Option<Vec<_>>>() else {
                    return Ok(Err(Reply::Failed("a row has no hotkey".to_owned())));
                };

                Ok(Ok(sample_hotkeys(&ranked, RANDOM_HOTKEYS, seed)
                    .into_iter()
                    .map(Request::hotkey)
                    .collect()))
            }
        }
    }
}

/// The first 50 of `ranked`, then `random` of the others drawn with `seed`, all in the order of
/// `ranked`. The same seed draws the same hotkeys from the same `ranked`.
fn sample_hotkeys(ranked: &[Hotkey], random: usize, seed: u64) -> Vec<Hotkey> {
    let (top, others) = ranked.split_at(TOP_HOTKEYS.min(ranked.len()));
    let mut rng = StdRng::seed_from_u64(seed);
    let mut drawn =
        rand::seq::index::sample(&mut rng, others.len(), random.min(others.len())).into_vec();
    drawn.sort_unstable();

    top.iter()
        .chain(drawn.into_iter().filter_map(|i| others.get(i)))
        .copied()
        .collect()
}

/// One request of a stake route.
struct Request {
    /// Whose stakes it lists.
    of: StakesOf,
    /// The path, without the leading slash.
    path: String,
    /// The parameter, as the field and the value that the other route's rows name it by.
    param: (&'static str, Value),
}

impl Request {
    fn subnet(netuid: NetUid) -> Request {
        Request {
            of: StakesOf::Subnet(netuid),
            path: format!("subnets/{netuid}/validators"),
            param: ("netuid", netuid.get().into()),
        }
    }

    fn hotkey(hotkey: Hotkey) -> Request {
        let address = hotkey.to_ss58();
        Request {
            of: StakesOf::Hotkey(hotkey),
            path: format!("validators/{address}/subnets"),
            param: ("hotkey", address.into()),
        }
    }

    /// `netuid=5`, or `hotkey=5F...`.
    fn key(&self) -> String {
        let (field, value) = &self.param;

        row_key(&json!({ *field: value }), &[field])
    }

    /// Fetches both sides at once. Every row is given the request's parameter, so that a row
    /// has the same key whichever route lists it.
    async fn exchange(&self, sides: &Sides) -> Exchange {
        let (field, value) = &self.param;
        let named = |mut rows: Vec<Value>| {
            for row in &mut rows {
                if let Value::Object(fields) = row {
                    fields.insert((*field).to_owned(), value.clone());
                }
            }
            rows
        };
        let (ours, theirs) = tokio::join!(
            sides.ours.rows(&self.path, Body::Array),
            sides.squid.rows(&self.path, Body::Array),
        );

        Exchange {
            key: self.key(),
            ours: ours.map(named),
            theirs: theirs.map(named),
        }
    }
}

/// The clock and every job's checkpoint at one moment.
struct Moment {
    clock: DateTime<Utc>,
    checkpoints: Vec<Checkpoint>,
}

impl Moment {
    async fn read(store: &Store) -> anyhow::Result<Moment> {
        Ok(Moment {
            clock: Utc::now(),
            checkpoints: store.checkpoints().await?,
        })
    }

    /// Where our 30-day window of the rows of `job` starts. `None` when the job has never run.
    fn window_start(&self, job: &str) -> Option<DateTime<Utc>> {
        let checkpoint = self.checkpoints.iter().find(|c| c.worker == job)?;

        Some(window_start(checkpoint.last_block_ts).0)
    }
}

/// Every request of a route with both sides' answers, and the moments around the fetches.
struct Fetched {
    requests: Vec<Request>,
    exchanges: Vec<Exchange>,
    before: Moment,
    after: Moment,
}

impl Fetched {
    /// Sends the requests of `route` to both sides, 4 at a time. `Err` as `StakeRoute::requests`.
    async fn fetch(
        route: StakeRoute,
        store: &Store,
        sides: &Sides,
        seed: u64,
    ) -> anyhow::Result<Result<Fetched, Reply>> {
        let requests = match route.requests(store, &sides.ours, seed).await? {
            Ok(requests) => requests,
            Err(reply) => return Ok(Err(reply)),
        };
        let before = Moment::read(store).await?;
        let exchanges = futures::stream::iter(&requests)
            .map(|request| request.exchange(sides))
            .buffered(IN_FLIGHT)
            .collect()
            .await;
        let after = Moment::read(store).await?;

        Ok(Ok(Fetched {
            requests,
            exchanges,
            before,
            after,
        }))
    }

    /// Where the 30-day window of the rows of `job` started on each side during the fetches,
    /// with no row yet. `None` when the job has never run.
    ///
    /// Our window starts 30 days before the job's checkpoint, which moves during the fetches.
    /// The squid's starts 30 days before its database clock.
    fn edge(&self, job: &str) -> Option<WindowEdge> {
        let (before, after) = (
            self.before.window_start(job)?,
            self.after.window_start(job)?,
        );
        let squid = |clock: DateTime<Utc>| window_start(Timestamp(clock)).0;

        Some(WindowEdge {
            ours: before.min(after)..=before.max(after),
            squid: squid(self.before.clock) - CLOCK_SLACK..=squid(self.after.clock) + CLOCK_SLACK,
            ts: BTreeMap::new(),
        })
    }

    /// Reads what the two APY deviations of `route` are decided from: the epochs and the basket
    /// snapshots at the edge of their windows, and the requests that the squid answered with a
    /// 500 where our rows hold one its SQL fails on.
    async fn deviation_context(
        &self,
        store: &Store,
        route: &'static str,
    ) -> anyhow::Result<DeviationContext> {
        let stake_row = |netuid: NetUid, hotkey: Hotkey| -> Key {
            let row = json!({ "netuid": netuid, "hotkey": hotkey });
            (route, row_key(&row, KEY))
        };

        let mut epochs = self.edge(EPOCHS.0);
        if let Some(edge) = &mut epochs {
            let (from, to) = edge.hull().into_inner();
            for (netuid, hotkey, ts) in store.epoch_times(Timestamp(from), Timestamp(to)).await? {
                let row = stake_row(netuid, hotkey);
                edge.ts.entry(row).or_default().push(ts.0);
            }
        }
        let mut baskets = self.edge(BASKETS.0);
        if let Some(edge) = &mut baskets {
            let (from, to) = edge.hull().into_inner();
            for (hotkey, ts) in store.basket_times(Timestamp(from), Timestamp(to)).await? {
                let row = stake_row(NetUid::ROOT, hotkey);
                edge.ts.entry(row).or_default().push(ts.0);
            }
        }

        let mut failing = BTreeSet::new();
        for (request, exchange) in self.requests.iter().zip(&self.exchanges) {
            if !matches!(
                (&exchange.ours, &exchange.theirs),
                (Ok(_), Err(Reply::Http(500)))
            ) {
                continue;
            }
            let windows = bt_api::stake_epoch_windows(store, request.of).await?;
            if windows.iter().any(squid_sql_fails) {
                failing.insert((route, exchange.key.clone()));
            }
        }

        Ok(DeviationContext {
            epochs,
            baskets,
            squid_sql_fails: failing,
            ..DeviationContext::default()
        })
    }
}

/// Waits until the `validators` window opens, then sends every request of `route` to both sides
/// and compares the answers, unless the snapshot moved meanwhile.
pub(super) async fn diff(
    store: &Store,
    sides: &Sides,
    route: StakeRoute,
    run: Run,
) -> anyhow::Result<RouteReport> {
    let name = route.name();
    let seed = matches!(route, StakeRoute::ValidatorSubnets).then_some(run.seed);
    let fetch = || Fetched::fetch(route, store, sides, run.seed);

    let outcome = match in_window(store, VALIDATORS, run.deadline, fetch).await? {
        Err(skip) => Outcome::Skipped(skip),
        Ok((snapshot, Err(ours))) => Outcome::Compared {
            at: At::Requests {
                snapshot,
                requests: 0,
                seed,
            },
            diffs: vec![Diff::NoSample { route: name, ours }],
            deviations: Vec::new(),
        },
        Ok((snapshot, Ok(fetched))) => {
            let known = fetched.deviation_context(store, name).await?;
            let (diffs, deviations) = compare(name, &fetched.exchanges, &route.rows(), known);
            Outcome::Compared {
                at: At::Requests {
                    snapshot,
                    requests: fetched.requests.len(),
                    seed,
                },
                diffs,
                deviations,
            }
        }
    };

    Ok(RouteReport {
        route: name,
        outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` hotkeys in rank order, the first of byte 0.
    fn ranked(n: u8) -> Vec<Hotkey> {
        (0..n).map(|byte| Hotkey::new([byte; 32])).collect()
    }

    #[test]
    fn sample_hotkeys_takes_the_top_50_then_others_in_rank_order_without_repeats() {
        let ranked = ranked(200);

        let sample = sample_hotkeys(&ranked, 50, 7);

        assert_eq!(sample.len(), 100);
        assert_eq!(sample[..50], ranked[..50]);
        assert!(sample.is_sorted(), "{sample:?}");
        let distinct: BTreeSet<&Hotkey> = sample.iter().collect();
        assert_eq!(distinct.len(), 100);
    }

    #[test]
    fn sample_hotkeys_draws_the_same_hotkeys_for_a_seed_and_others_for_another() {
        let ranked = ranked(200);

        let sample = sample_hotkeys(&ranked, 50, 7);

        assert_eq!(sample_hotkeys(&ranked, 50, 7), sample);
        assert_ne!(sample_hotkeys(&ranked, 50, 8), sample);
    }

    #[test]
    fn sample_hotkeys_takes_every_hotkey_when_there_are_too_few_to_draw_from() {
        assert_eq!(sample_hotkeys(&ranked(30), 50, 7), ranked(30));
        assert_eq!(sample_hotkeys(&ranked(80), 50, 7), ranked(80));
        assert_eq!(sample_hotkeys(&[], 50, 7), []);
    }

    #[test]
    fn a_request_is_keyed_by_its_parameter() {
        let alice = Hotkey::from_ss58("5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY").unwrap();

        let subnet = Request::subnet(NetUid::new(5));
        let hotkey = Request::hotkey(alice);

        assert_eq!(subnet.path, "subnets/5/validators");
        assert_eq!(subnet.key(), "netuid=5");
        assert_eq!(
            hotkey.path,
            "validators/5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY/subnets"
        );
        assert_eq!(
            hotkey.key(),
            "hotkey=5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
        );
    }
}

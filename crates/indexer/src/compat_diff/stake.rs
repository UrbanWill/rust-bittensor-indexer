//! `/subnets/{netuid}/validators` and `/validators/{hotkey}/subnets`, read from the `validators`
//! snapshot. Each route is many requests: one for every subnet, or one for each hotkey of a
//! sample.

use super::client::{Api, Body};
use super::compare::{Diff, Reply, row_key};
use super::deviation::{APY_FIELDS, DeviationContext, Key, WindowEdge};
use super::snapshot::in_window;
use super::{
    At, Exchange, Outcome, Route, RouteReport, Rows, Run, Sides, compare_exchanges, validators,
};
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

const IN_FLIGHT: usize = 4;

const TOP_HOTKEYS: usize = 50;

const RANDOM_HOTKEYS: usize = 50;

const SQUID_CLOCK_SLACK: TimeDelta = TimeDelta::seconds(60);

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
            StakeRoute::SubnetValidators => Route::SubnetValidators.name(),
            StakeRoute::ValidatorSubnets => Route::ValidatorSubnets.name(),
        }
    }

    pub(super) const fn rows(self) -> Rows {
        Rows {
            key: KEY,
            keep: match self {
                StakeRoute::SubnetValidators => {
                    &["hotkey", "stake", "thirty_day_apy", "thirty_day_apy_gross"]
                }
                StakeRoute::ValidatorSubnets => {
                    &["netuid", "stake", "thirty_day_apy", "thirty_day_apy_gross"]
                }
            },
            apy: APY_FIELDS,
            sort: "stake",
        }
    }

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

struct Request {
    of: StakesOf,
    path: String,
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

    fn key(&self) -> String {
        let (field, value) = &self.param;

        row_key(&json!({ *field: value }), &[field])
    }

    async fn exchange(&self, sides: &Sides) -> Exchange {
        let (field, value) = &self.param;
        // With the parameter in it, a row has the same key whichever route lists it.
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

    fn window_start(&self, job: &str) -> Option<DateTime<Utc>> {
        let checkpoint = self.checkpoints.iter().find(|c| c.worker == job)?;

        Some(window_start(checkpoint.last_block_ts).0)
    }
}

struct Fetched {
    requests: Vec<Request>,
    exchanges: Vec<Exchange>,
    before: Moment,
    after: Moment,
}

impl Fetched {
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

    fn edge(&self, job: &str) -> Option<WindowEdge> {
        let (before, after) = (
            self.before.window_start(job)?,
            self.after.window_start(job)?,
        );
        let squid = |clock: DateTime<Utc>| window_start(Timestamp(clock)).0;

        Some(WindowEdge {
            ours: before.min(after)..=before.max(after),
            squid: squid(self.before.clock) - SQUID_CLOCK_SLACK
                ..=squid(self.after.clock) + SQUID_CLOCK_SLACK,
            ts: BTreeMap::new(),
        })
    }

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
            let (diffs, deviations) =
                compare_exchanges(name, &fetched.exchanges, &route.rows(), known);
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

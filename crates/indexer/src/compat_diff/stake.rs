//! `/subnets/{netuid}/validators` and `/validators/{hotkey}/subnets`, read from the `validators`
//! snapshot. Each route is many requests: one for every subnet, or one for each hotkey of a
//! sample.

use super::client::{Api, Body};
use super::compare::{Diff, Reply, row_key};
use super::deviation::{APY_FIELDS, DeviationContext, Key, WindowEdges, split_deviations};
use super::snapshot::in_window;
use super::{
    At, Exchange, Outcome, Route, RouteReport, Rows, Run, Sides, exchange_diffs, poll, validators,
};
use bt_api::StakesOf;
use bt_domain::{
    BASKETS, Checkpoint, EPOCHS, Head, Hotkey, NetUid, Schedule, Timestamp, VALIDATORS,
    newest_scheduled, squid_sql_fails,
};
use bt_store::Store;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use rand::SeedableRng;
use rand::rngs::StdRng;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;

const IN_FLIGHT: usize = 4;

const TOP_HOTKEYS: usize = 50;

const RANDOM_HOTKEYS: usize = 50;

const APY_JOBS: [(&str, Schedule); 2] = [EPOCHS, BASKETS];

/// At a read every 12 seconds, the APY jobs get 2 minutes to commit.
const APY_JOB_REREADS: u32 = 10;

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
                if ranked.is_empty() {
                    return Ok(Err(Reply::Failed("the array is empty".to_owned())));
                }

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
    head: Option<Head>,
    checkpoints: Vec<Checkpoint>,
}

impl Moment {
    async fn read(store: &Store) -> anyhow::Result<Moment> {
        Ok(Moment {
            clock: Utc::now(),
            head: store.chain_head().await?,
            checkpoints: store.checkpoints().await?,
        })
    }

    fn checkpoint(&self, job: &str) -> Option<&Checkpoint> {
        self.checkpoints.iter().find(|c| c.worker == job)
    }

    /// Whether the APY jobs have committed every row up to `clock`: the head is at or past
    /// `clock`, and each job is at the newest block its schedule selects at or below the head.
    /// A job that has never run has no row to commit.
    fn has_committed(&self, clock: DateTime<Utc>) -> bool {
        self.head.is_some_and(|head| {
            head.ts.0 >= clock
                && APY_JOBS.iter().all(|(job, schedule)| {
                    self.checkpoint(job).is_none_or(|checkpoint| {
                        checkpoint.last_block >= newest_scheduled(*schedule, head.number)
                    })
                })
        })
    }
}

/// Waits until the APY jobs have committed every row up to `clock`, or until the last reread.
/// The squid may have counted a row that our jobs had yet to commit when it answered.
async fn wait_for_apy_jobs<E>(
    clock: DateTime<Utc>,
    every: Duration,
    mut read: impl AsyncFnMut() -> Result<Moment, E>,
) -> Result<(), E> {
    let committed = async || Ok(read().await?.has_committed(clock).then_some(()));
    poll::until(every, APY_JOB_REREADS, committed).await?;

    Ok(())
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

    fn edges(&self, job: &str) -> Option<WindowEdges> {
        let checkpoint = |moment: &Moment| Some(moment.checkpoint(job)?.last_block_ts.0);

        Some(WindowEdges::during(
            (checkpoint(&self.before)?, checkpoint(&self.after)?),
            (self.before.clock, self.after.clock),
        ))
    }

    /// What explains the documented deviations among `diffs`. The rows at the edges of the
    /// windows are read only when an APY differs, after a wait for the APY jobs at reads `every`
    /// apart.
    async fn deviation_context(
        &self,
        store: &Store,
        route: &'static str,
        diffs: &[Diff],
        every: Duration,
    ) -> anyhow::Result<DeviationContext> {
        let stake_row = |netuid: NetUid, hotkey: Hotkey| -> Key {
            let row = json!({ "netuid": netuid, "hotkey": hotkey });
            (route, row_key(&row, KEY))
        };

        let (mut epochs, mut baskets) = (None, None);
        let apy_differs = diffs
            .iter()
            .any(|diff| matches!(diff, Diff::Field { field, .. } if APY_FIELDS.contains(field)));
        if apy_differs {
            wait_for_apy_jobs(self.after.clock, every, || Moment::read(store)).await?;
            epochs = self.edges(EPOCHS.0);
            baskets = self.edges(BASKETS.0);
        }
        if let Some(edges) = &mut epochs {
            for span in [edges.start, edges.end] {
                let (after, to) = (Timestamp(span.after), Timestamp(span.to));
                for (netuid, hotkey, ts) in store.epoch_times(after, to).await? {
                    let row = stake_row(netuid, hotkey);
                    edges.ts.entry(row).or_default().push(ts.0);
                }
            }
        }
        if let Some(edges) = &mut baskets {
            for span in [edges.start, edges.end] {
                let (after, to) = (Timestamp(span.after), Timestamp(span.to));
                for (hotkey, ts) in store.basket_times(after, to).await? {
                    let row = stake_row(NetUid::ROOT, hotkey);
                    edges.ts.entry(row).or_default().push(ts.0);
                }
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
            let (diffs, tied) = exchange_diffs(name, &fetched.exchanges, &route.rows());
            let known = fetched
                .deviation_context(store, name, &diffs, run.poll_every)
                .await?;
            let (diffs, deviations) = split_deviations(diffs, &DeviationContext { tied, ..known });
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
    use bt_domain::{BlockNumber, Mode};
    use chrono::{TimeDelta, TimeZone};
    use std::convert::Infallible;
    use tokio::time::Instant;

    /// The clock at the end of the fetches.
    fn fetched_at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2025, 10, 13, 16, 10, 10).unwrap()
    }

    fn checkpoint(job: &str, block: u32) -> Checkpoint {
        Checkpoint {
            worker: job.to_owned(),
            mode: Mode::Live,
            start_block: BlockNumber::new(1),
            last_block: BlockNumber::new(block),
            last_block_ts: Timestamp(fetched_at()),
            target_block: BlockNumber::new(block),
            blocks_per_sec: 1.0,
            updated_at: Timestamp(fetched_at()),
        }
    }

    /// A moment with the head at block `head`, whose time is `secs` seconds past `fetched_at()`,
    /// and with each of `jobs` at its block.
    fn moment(head: u32, secs: i64, jobs: &[(&str, u32)]) -> Moment {
        Moment {
            clock: fetched_at(),
            head: Some(Head {
                number: BlockNumber::new(head),
                ts: Timestamp(fetched_at() + TimeDelta::seconds(secs)),
            }),
            checkpoints: jobs
                .iter()
                .map(|(job, block)| checkpoint(job, *block))
                .collect(),
        }
    }

    #[test]
    fn has_committed_needs_a_head_at_or_past_the_clock() {
        let jobs = [("epochs", 9_491_345), ("baskets", 9_491_000)];

        assert!(moment(9_491_345, 0, &jobs).has_committed(fetched_at()));
        assert!(!moment(9_491_345, -1, &jobs).has_committed(fetched_at()));
        let no_head = Moment {
            head: None,
            ..moment(9_491_345, 0, &jobs)
        };
        assert!(!no_head.has_committed(fetched_at()));
    }

    #[test]
    fn has_committed_needs_each_apy_job_at_its_newest_scheduled_block() {
        let committed =
            |head, jobs: &[(&str, u32)]| moment(head, 0, jobs).has_committed(fetched_at());

        assert!(!committed(
            9_491_345,
            &[("epochs", 9_491_344), ("baskets", 9_491_000)]
        ));
        assert!(committed(
            9_491_499,
            &[("epochs", 9_491_499), ("baskets", 9_491_000)]
        ));
        assert!(!committed(
            9_491_500,
            &[("epochs", 9_491_500), ("baskets", 9_491_000)]
        ));
        assert!(committed(
            9_491_500,
            &[("epochs", 9_491_500), ("baskets", 9_491_500)]
        ));
    }

    #[test]
    fn has_committed_skips_a_job_that_has_never_run_and_the_jobs_without_an_apy() {
        let jobs = [("epochs", 9_491_345), ("validators", 9_491_200)];

        assert!(moment(9_491_345, 0, &jobs).has_committed(fetched_at()));
    }

    /// A head that was two blocks short of the clock when the fetches ended, and moves a block
    /// every 12 seconds. The `epochs` job is `behind` blocks behind it.
    fn moving_head(behind: u32) -> impl AsyncFnMut() -> Result<Moment, Infallible> {
        let began = Instant::now();
        async move || {
            let blocks = u32::try_from(began.elapsed().as_secs() / 12).unwrap();
            let head = 9_491_300 + blocks;
            let secs = i64::from(blocks) * 12 - 24;
            Ok(moment(head, secs, &[("epochs", head - behind)]))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn wait_for_apy_jobs_reads_until_the_jobs_have_committed_past_the_fetches() {
        let began = Instant::now();

        let waited = wait_for_apy_jobs(fetched_at(), Duration::from_secs(12), moving_head(0)).await;

        assert_eq!(waited, Ok(()));
        assert_eq!(began.elapsed(), Duration::from_secs(24));
    }

    #[tokio::test(start_paused = true)]
    async fn wait_for_apy_jobs_goes_on_after_two_minutes() {
        let began = Instant::now();

        let waited = wait_for_apy_jobs(fetched_at(), Duration::from_secs(12), moving_head(1)).await;

        assert_eq!(waited, Ok(()));
        assert_eq!(began.elapsed(), Duration::from_secs(120));
    }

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

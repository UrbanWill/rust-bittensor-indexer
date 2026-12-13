//! The epoch APY and the root APR of a validator's stake, and the span of chain time each is
//! measured over.

use crate::{Alpha, BlockNumber, Rao, Take, Timestamp};
use chrono::{DateTime, TimeDelta, Utc};
use std::num::NonZeroU64;

const YEAR_SECS: f64 = 365.25 * 86_400.0;

/// The shortest covered span a yield is annualized over. A shorter span gives no value, because
/// a few hours of dividends say little about a year.
pub const MIN_SPAN_SECS: u64 = 7 * 86_400;

/// The fewest earning epochs, or basket snapshots, a yield is computed from. Also the fewest
/// epochs of a subnet that make it measurable, so that a hotkey with no earning epoch earned 0.
/// With fewer points, one epoch or one snapshot sets the yield of a year.
const MIN_POINTS: u64 = 10;

/// The largest share price step between two snapshots that still gives a root APR.
const MAX_PRICE_STEP: f64 = 2.0;

/// One whole unit in the raw bits of an `I96F32`.
const I96F32_ONE: f64 = (1_u64 << 32) as f64;

/// Where a job's history starts: its `start_block`, and the chain time of the first block it
/// committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobStart {
    /// The job's `start_block`.
    pub block: BlockNumber,
    /// The chain time of the first block the job committed.
    pub ts: Timestamp,
}

/// A subnet's registration as the `subnet` table holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registered {
    /// The block the subnet was registered at.
    pub block: BlockNumber,
    /// The chain time of the first block at which the indexer read this registration.
    pub seen_ts: Timestamp,
}

/// The span of chain time a yield is measured over. A row counts when its time is after `since`
/// and not after `until`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// Where the span starts.
    pub since: Timestamp,
    /// The anchor, where the span ends.
    pub until: Timestamp,
}

impl Span {
    /// The part of the 30 days before `anchor` that the indexer covers. `anchor` is the
    /// `last_block_ts` of the job's checkpoint.
    ///
    /// The span starts at the latest of three times:
    ///
    /// - `anchor − 30 days`.
    /// - `job.ts`, where the job's history starts. The indexer holds no row from before it.
    /// - The registration of the subnet, when `registered` is after `job.block`. The job read
    ///   that subnet's first block, so `seen_ts` is the time of the registration.
    ///
    /// A subnet registered at or before `job.block` is older than the job's history, so the job
    /// covers it from `job.ts`. `registered` is `None` for a yield that belongs to no subnet.
    pub fn covered(anchor: Timestamp, job: JobStart, registered: Option<Registered>) -> Span {
        let thirty_days_before = anchor
            .0
            .checked_sub_signed(TimeDelta::days(30))
            .unwrap_or(DateTime::<Utc>::MIN_UTC);
        let registered_in_history = registered
            .filter(|registered| registered.block > job.block)
            .map(|registered| registered.seen_ts);

        Span {
            since: Timestamp(thirty_days_before)
                .max(job.ts)
                .max(registered_in_history.unwrap_or(job.ts)),
            until: anchor,
        }
    }

    /// The whole seconds of the span. A span that starts at or after its end has 0.
    pub fn secs(&self) -> u64 {
        let secs = self
            .until
            .0
            .signed_duration_since(self.since.0)
            .num_seconds();
        u64::try_from(secs).unwrap_or(0)
    }
}

/// How a yield is annualized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldKind {
    /// Compounded per epoch. A subnet stake has one.
    Apy,
    /// A simple rate. A root stake has one.
    Apr,
}

/// A stake's yield over the span the indexer covers, as fractions, so 0.59 means 59%.
///
/// `None` means there is not enough data. `Some(0.0)` means the stake earned nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Yield {
    /// How the values are annualized.
    pub kind: YieldKind,
    /// The yield a nominator receives, after the validator's take.
    pub net: Option<f64>,
    /// The yield before the validator's take. Always `None` for an APR.
    pub gross: Option<f64>,
    /// The seconds of the covered span, which the values are annualized over.
    pub window_secs: u64,
    /// How many earning epochs, or basket snapshots, the span holds.
    pub points: u64,
}

impl Yield {
    /// The yield of a stake whose job has no known history: no value over a span of 0.
    pub fn unknown(kind: YieldKind) -> Yield {
        Yield {
            kind,
            net: None,
            gross: None,
            window_secs: 0,
            points: 0,
        }
    }
}

/// One hotkey's dividend at one epoch of a subnet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpochYield {
    /// The dividend.
    pub dividend: Alpha,
    /// The hotkey's alpha at the epoch.
    pub stake_at_epoch: Alpha,
}

/// The sums over one hotkey's earning epochs on one subnet in the covered span. An epoch earns
/// when its dividend is above 0. A hotkey with no earning epoch has no sums.
///
/// The store computes them in SQL, so that a request reads one row and not every epoch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EpochSums {
    /// How many epochs earned.
    pub epochs: NonZeroU64,
    /// `Σ ln(1 + y)`, where `y` is `dividend / stake_at_epoch`, or 0 at a stake of 0.
    pub log_growth: f64,
    /// `Σ ln(1 + y / (1 − take))`, the same sum before the validator's take. `None` at a take of
    /// 1 or more, where the division has no value.
    pub log_growth_gross: Option<f64>,
}

impl EpochSums {
    /// Sums `epochs` as the store's SQL does, for a test that has the rows. `take` is the
    /// validator's take. `None` when no epoch earned.
    pub fn of(epochs: &[EpochYield], take: Take) -> Option<EpochSums> {
        let take = take.fraction();
        let earned = epochs.iter().filter(|epoch| epoch.dividend > Alpha::ZERO);
        let log_growth = |kept: f64| -> f64 {
            earned
                .clone()
                .map(|epoch| (1.0 + epoch_yield(epoch) / kept).ln())
                .sum()
        };

        Some(EpochSums {
            epochs: NonZeroU64::new(earned.clone().count() as u64)?,
            log_growth: log_growth(1.0),
            log_growth_gross: (take < 1.0).then(|| log_growth(1.0 - take)),
        })
    }
}

/// What the epoch APY of one hotkey on one subnet is computed from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EpochWindow {
    /// The sums over the hotkey's earning epochs, or `None` when it has none.
    pub earned: Option<EpochSums>,
    /// The validator's take, or 0 when the hotkey has no validator row.
    pub take: Take,
    /// The epochs the subnet ran in the covered span. An epoch that paid no hotkey counts. The
    /// subnet is measurable from 10 of them.
    pub subnet_epochs: u64,
    /// The seconds of the covered span, from `Span::secs`.
    pub window_secs: u64,
}

/// Compounds a window's per-epoch yields and annualizes them over the covered span.
///
/// With 10 or more earning epochs, net is `exp(Σ ln(1 + y))^(Y / W) − 1`, where `y` is
/// `dividend / stake_at_epoch`, `Y` is the seconds in 365.25 days, and `W` is `window_secs`.
/// Gross divides each `y` by `1 − take` first. With no earning epoch on a measurable subnet,
/// both are 0. In every other case both are `None`.
///
/// Both are `None` when `window_secs` is under `MIN_SPAN_SECS`, whatever the epochs. Gross is
/// `None` at a take of 1 or more, and a value that is not finite is `None`.
pub fn epoch_apy(w: &EpochWindow) -> Yield {
    let covered = w.window_secs >= MIN_SPAN_SECS;

    Yield {
        kind: YieldKind::Apy,
        net: covered
            .then(|| annualized(w, |earned| Some(earned.log_growth)))
            .flatten(),
        gross: (covered && w.take.fraction() < 1.0)
            .then(|| annualized(w, |earned| earned.log_growth_gross))
            .flatten(),
        window_secs: w.window_secs,
        points: w.earned.map_or(0, |earned| earned.epochs.get()),
    }
}

/// Returns the annualized yield of the window, compounded from the sum that `log_growth` picks.
fn annualized(w: &EpochWindow, log_growth: impl FnOnce(&EpochSums) -> Option<f64>) -> Option<f64> {
    let Some(earned) = &w.earned else {
        return (w.subnet_epochs >= MIN_POINTS).then_some(0.0);
    };
    if earned.epochs.get() < MIN_POINTS {
        return None;
    }

    let apy = log_growth(earned)?
        .exp()
        .powf(YEAR_SECS / w.window_secs as f64)
        - 1.0;
    apy.is_finite().then_some(apy)
}

fn epoch_yield(epoch: &EpochYield) -> f64 {
    if epoch.stake_at_epoch == Alpha::ZERO {
        0.0
    } else {
        epoch.dividend.get() as f64 / epoch.stake_at_epoch.get() as f64
    }
}

/// One basket snapshot of a validator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BasketPoint {
    /// The time of the snapshot's block.
    pub ts: Timestamp,
    /// The basket's net asset value.
    pub nav_tao: Rao,
    /// The shares root stakers own.
    pub shares: u64,
    /// The raw bits of the `I96F32` `BasketRate`.
    pub rate_bits: i128,
}

/// The sums over a validator's basket snapshots in the covered span. A snapshot is priced when
/// it has shares and a NAV above 0. Its share price is then `nav_tao / shares`.
///
/// The store computes them in SQL, so that a request reads one row and not every snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RootWindow {
    /// How many snapshots the span holds.
    pub snapshots: u64,
    /// How many of them are priced.
    pub priced: u64,
    /// The largest step of the share price from one snapshot to the next, as the larger price
    /// over the smaller. It counts the steps between two priced snapshots, and is 1 when the
    /// span has none.
    pub max_price_step: f64,
    /// `Σ rate_delta × price` over the priced snapshots after the first. `rate_delta` is the
    /// change of `rate_bits` since the snapshot before, over 2^32, which is the interval's new
    /// shares per rao. `price` is the share price of the snapshot that ends the interval.
    pub window_yield: f64,
}

impl RootWindow {
    /// Sums `points` as the store's SQL does, for a test that has the rows. `points` are ordered
    /// by `ts`.
    ///
    /// `None` when `rate_bits` changes between two snapshots by more than an `i128` holds. The
    /// SQL takes the difference in `numeric`, which has no such limit.
    pub fn of(points: &[BasketPoint]) -> Option<RootWindow> {
        let mut max_price_step: f64 = 1.0;
        let mut window_yield = 0.0;
        for (prev, point) in points.iter().zip(points.iter().skip(1)) {
            // The difference is taken in `i128` because an `f64` holds only 53 of the 128 bits.
            let rate_delta = point.rate_bits.checked_sub(prev.rate_bits)? as f64 / I96F32_ONE;
            let Some(price) = share_price(point) else {
                continue;
            };
            window_yield += rate_delta * price;
            if let Some(prev_price) = share_price(prev) {
                max_price_step = max_price_step
                    .max(price / prev_price)
                    .max(prev_price / price);
            }
        }

        Some(RootWindow {
            snapshots: points.len() as u64,
            priced: points.iter().filter_map(share_price).count() as u64,
            max_price_step,
            window_yield,
        })
    }
}

fn share_price(point: &BasketPoint) -> Option<f64> {
    (point.shares > 0 && point.nav_tao > Rao::new(0))
        .then(|| point.nav_tao.get() as f64 / point.shares as f64)
}

/// Returns the simple annual rate a validator's root stakers earned over the covered span of
/// `window_secs` seconds. Net is `None` when the snapshots cannot give a rate, and gross is
/// always `None`.
///
/// Each interval's new shares per rao are valued at the share price of the snapshot that ends
/// the interval. The sum is annualized over `window_secs`, so a fund that has snapshots for
/// only a part of the span earned nothing in the rest of it.
///
/// Net is `None` when `window_secs` is under `MIN_SPAN_SECS`, with fewer than 10 snapshots,
/// with a snapshot that has no shares or no NAV, and with a share price that more than doubles
/// or halves between two snapshots.
pub fn root_apr(w: &RootWindow, window_secs: u64) -> Yield {
    let measured = window_secs >= MIN_SPAN_SECS
        && w.snapshots >= MIN_POINTS
        && w.priced == w.snapshots
        && w.max_price_step <= MAX_PRICE_STEP;
    let apr = w.window_yield * YEAR_SECS / window_secs as f64;

    Yield {
        kind: YieldKind::Apr,
        net: (measured && apr.is_finite()).then_some(apr),
        gross: None,
        window_secs,
        points: w.snapshots,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const WEEK_SECS: u64 = 604_800;
    const TEN_DAYS_SECS: u64 = 864_000;
    const THIRTY_DAYS_SECS: u64 = 2_592_000;
    const ALPHA: u64 = 1_000_000_000_000;

    /// A dividend of 0.1%: 1 on a stake of 1,000.
    const EARNED: EpochYield = EpochYield {
        dividend: Alpha::new(1),
        stake_at_epoch: Alpha::new(1_000),
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp(DateTime::from_timestamp(secs, 0).unwrap())
    }

    fn take(raw: u16) -> Take {
        Take::new(raw)
    }

    fn apy_of(yields: &[EpochYield], take: Take, measurable: bool, window_secs: u64) -> Yield {
        epoch_apy(&EpochWindow {
            earned: EpochSums::of(yields, take),
            take,
            subnet_epochs: if measurable { 10 } else { 9 },
            window_secs,
        })
    }

    /// The net and the gross of a yield.
    fn values(y: Yield) -> (Option<f64>, Option<f64>) {
        (y.net, y.gross)
    }

    /// The root APR of `points` over a covered span of `window_secs`.
    fn apr_over(points: &[BasketPoint], window_secs: u64) -> Option<f64> {
        root_apr(&RootWindow::of(points)?, window_secs).net
    }

    /// The root APR of `points` over the span from the first of them to the last.
    fn apr_of(points: &[BasketPoint]) -> Option<f64> {
        let span = Span {
            since: points.first()?.ts,
            until: points.last()?.ts,
        };
        apr_over(points, span.secs())
    }

    /// Ten epochs with a different dividend and stake each.
    fn mixed_epochs() -> Vec<EpochYield> {
        (1_200_000..)
            .step_by(37_000)
            .zip((9_000_000_000..).step_by(250_000_000))
            .take(10)
            .map(|(dividend, stake_at_epoch)| EpochYield {
                dividend: Alpha::new(dividend),
                stake_at_epoch: Alpha::new(stake_at_epoch),
            })
            .collect()
    }

    /// `want` is the exact value of the formula. The `f64` sum of `ln(1 + y)` rounds each term,
    /// and the annualizing power multiplies that error.
    #[track_caller]
    fn assert_close(got: Option<f64>, want: f64) {
        let got = got.expect("a value");
        assert!(got.is_finite(), "{got}");
        assert!(
            (got - want).abs() <= 1e-10 * want.abs().max(1.0),
            "{got} is not {want}"
        );
    }

    /// Passes when the two agree to 10 decimal places.
    #[track_caller]
    fn assert_ten_places(got: Option<f64>, want: f64) {
        let got = got.expect("a value");
        assert!(got.is_finite(), "{got}");
        assert!((got - want).abs() < 5e-11, "{got} is not {want}");
    }

    /// Snapshots `step_secs` apart.
    fn basket(
        step_secs: usize,
        rows: impl IntoIterator<Item = (u64, u64, i128)>,
    ) -> Vec<BasketPoint> {
        (1_762_000_000..)
            .step_by(step_secs)
            .zip(rows)
            .map(|(secs, (nav_tao, shares, rate_bits))| BasketPoint {
                ts: at(secs),
                nav_tao: Rao::new(nav_tao),
                shares,
                rate_bits,
            })
            .collect()
    }

    /// `n` snapshots of a fund at a share price of 1.25 whose rate grows by 2^-16 per interval.
    /// They are 6,000 seconds apart, the time 500 blocks take.
    fn steady(n: usize) -> Vec<BasketPoint> {
        let rates = (0..).step_by(65_536).take(n);
        basket(
            6_000,
            rates.map(|rate_bits| (1_250_000_000_000, ALPHA, rate_bits)),
        )
    }

    /// 102 snapshots of `steady`, which span 606,000 seconds, a little over 7 days.
    fn steady_week() -> Vec<BasketPoint> {
        steady(102)
    }

    /// The annual rate of `steady` over its own span: `2^-16 × 1.25 × 31,557,600 / 6,000`.
    const STEADY_APR: f64 = 13_149.0 / 131_072.0;

    /// The share prices of the falling fund, which fall from 1 by 0.05 per snapshot.
    fn falling_prices() -> [f64; 11] {
        std::array::from_fn(|i| 1.0 - 0.05 * i as f64)
    }

    /// A fund over 10 days: daily snapshots of 10^12 shares at `share_prices`, with a rate that
    /// starts at 2^70 bits and grows by `i × (2^22 + 1)` bits in interval `i`.
    fn daily_fund(share_prices: [f64; 11]) -> Vec<BasketPoint> {
        let rates = (0..).step_by(4_194_305).scan(1_i128 << 70, |rate, delta| {
            *rate = rate.checked_add(delta)?;
            Some(*rate)
        });
        let navs = share_prices.map(|price| (price * ALPHA as f64).round() as u64);
        basket(
            86_400,
            navs.into_iter()
                .zip(rates)
                .map(|(nav_tao, rate_bits)| (nav_tao, ALPHA, rate_bits)),
        )
    }

    const ZERO: (Option<f64>, Option<f64>) = (Some(0.0), Some(0.0));
    const NULL: (Option<f64>, Option<f64>) = (None, None);

    /// `1.001^(12 × 31,557,600 / 604,800) − 1`: 12 epochs of 0.1% in a span of 7 days.
    const EARNER_NET: f64 = 0.869_797_234_562_390_1;

    /// `1.001^(12 × 31,557,600 / 864,000) − 1`: the same epochs in a span of 10 days.
    const EARNER_NET_OVER_10_DAYS: f64 = 0.549_730_424_287_001_3;

    /// `1.001^(12 × 31,557,600 / 2,592,000) − 1`: the same epochs in a span of 30 days.
    const EARNER_NET_OVER_30_DAYS: f64 = 0.157_227_431_223_045_8;

    #[test]
    fn apy_matches_each_case_of_the_table() {
        let earner = [EARNED; 12];
        let (measurable, young) = (true, false);

        let ten_or_more = apy_of(&earner, Take::ZERO, measurable, WEEK_SECS);
        assert_close(ten_or_more.net, EARNER_NET);
        assert_close(ten_or_more.gross, EARNER_NET);
        assert_eq!(ten_or_more.kind, YieldKind::Apy);
        assert_eq!((ten_or_more.window_secs, ten_or_more.points), (604_800, 12));

        // Gross compounds `y / (1 − take)` per epoch, so it is not net over `1 − take`.
        let with_take = apy_of(&earner, take(11_796), measurable, WEEK_SECS);
        assert_close(with_take.net, EARNER_NET);
        assert_close(with_take.gross, 1.144_956_704_595_271);

        let mixed = mixed_epochs();
        let thirty_days = apy_of(&mixed, take(11_796), young, THIRTY_DAYS_SECS);
        assert_close(thirty_days.net, 0.016_558_169_267_574_68);
        assert_close(thirty_days.gross, 0.020_229_013_617_652_98);
        let seven_days = apy_of(&mixed, Take::ZERO, young, WEEK_SECS);
        assert_close(seven_days.net, 0.072_918_467_292_416_39);

        let no_stake = [EpochYield {
            dividend: Alpha::new(5),
            stake_at_epoch: Alpha::new(0),
        }; 10];
        assert_eq!(
            values(apy_of(&no_stake, Take::ZERO, young, WEEK_SECS)),
            ZERO
        );

        let earner_at_full_take = apy_of(&earner, take(65_535), measurable, WEEK_SECS);
        assert_close(earner_at_full_take.net, EARNER_NET);
        assert_eq!(earner_at_full_take.gross, None);
        let idle_at_full_take = apy_of(&[], take(65_535), measurable, WEEK_SECS);
        assert_eq!(values(idle_at_full_take), (Some(0.0), None));

        let idle = apy_of(&[], Take::ZERO, measurable, WEEK_SECS);
        assert_eq!(values(idle), ZERO);
        assert_eq!((idle.window_secs, idle.points), (604_800, 0));

        let sparse = apy_of(&[EARNED; 3], Take::ZERO, measurable, WEEK_SECS);
        assert_eq!(values(sparse), NULL);
        assert_eq!((sparse.window_secs, sparse.points), (604_800, 3));
    }

    #[test]
    fn apy_null_rules() {
        let earner = [EARNED; 12];
        let (measurable, young) = (true, false);

        for n in 1..=9 {
            let few = vec![EARNED; n];
            assert_eq!(
                values(apy_of(&few, Take::ZERO, measurable, WEEK_SECS)),
                NULL,
                "{n}"
            );
            assert_eq!(
                values(apy_of(&few, Take::ZERO, young, WEEK_SECS)),
                NULL,
                "{n}"
            );
        }

        let idle_on_young_subnet = apy_of(&[], Take::ZERO, young, WEEK_SECS);
        assert_eq!(values(idle_on_young_subnet), NULL);

        let unpaid = EpochYield {
            dividend: Alpha::new(0),
            stake_at_epoch: Alpha::new(1_000),
        };
        let mut nine_paid = vec![EARNED; 9];
        nine_paid.extend([unpaid; 3]);
        assert_eq!(
            values(apy_of(&nine_paid, Take::ZERO, measurable, WEEK_SECS)),
            NULL
        );
        assert_eq!(
            values(apy_of(&[unpaid; 12], Take::ZERO, measurable, WEEK_SECS)),
            ZERO
        );

        let overflowing = [EpochYield {
            dividend: Alpha::new(u64::MAX),
            stake_at_epoch: Alpha::new(1),
        }; 10];
        assert_eq!(
            values(apy_of(&overflowing, Take::ZERO, measurable, WEEK_SECS)),
            NULL
        );

        // Just under a take of 100%, only the gross yields are large enough to overflow.
        let gross_overflows = apy_of(&earner, take(65_534), measurable, WEEK_SECS);
        assert_close(gross_overflows.net, EARNER_NET);
        assert_eq!(gross_overflows.gross, None);
    }

    /// The 12 hours of a database that started at the head hold 12 epochs, which is over the
    /// minimum of points. The span decides.
    #[test]
    fn a_span_under_7_days_gives_no_apy_and_still_reports_the_span_and_the_points() {
        let earner = [EARNED; 12];
        let measurable = true;

        let half_a_day = apy_of(&earner, Take::ZERO, measurable, 43_200);
        let a_second_short = apy_of(&earner, Take::ZERO, measurable, MIN_SPAN_SECS - 1);
        let idle = apy_of(&[], Take::ZERO, measurable, MIN_SPAN_SECS - 1);
        let no_span = apy_of(&earner, Take::ZERO, measurable, 0);

        assert_eq!(values(half_a_day), NULL);
        assert_eq!((half_a_day.window_secs, half_a_day.points), (43_200, 12));
        assert_eq!(values(a_second_short), NULL);
        assert_eq!(a_second_short.window_secs, 604_799);
        assert_eq!(values(idle), NULL);
        assert_eq!(values(no_span), NULL);
        assert_close(
            apy_of(&earner, Take::ZERO, measurable, MIN_SPAN_SECS).net,
            EARNER_NET,
        );
    }

    const ANCHOR_SECS: i64 = 1_762_000_000;

    fn before_anchor(secs: u64) -> Timestamp {
        let secs = i64::try_from(secs).unwrap();
        at(ANCHOR_SECS.checked_sub(secs).unwrap())
    }

    fn job_started(secs_before_anchor: u64) -> JobStart {
        JobStart {
            block: BlockNumber::new(1_000),
            ts: before_anchor(secs_before_anchor),
        }
    }

    fn covered_secs(job: JobStart, registered: Option<Registered>) -> u64 {
        Span::covered(at(ANCHOR_SECS), job, registered).secs()
    }

    #[test]
    fn a_job_with_30_days_of_history_or_more_covers_the_full_30_days() {
        let forty_days = 40 * 86_400;

        let span = Span::covered(at(ANCHOR_SECS), job_started(forty_days), None);

        assert_eq!(span.since, before_anchor(THIRTY_DAYS_SECS));
        assert_eq!(span.until, at(ANCHOR_SECS));
        assert_eq!(span.secs(), 2_592_000);
        assert_eq!(covered_secs(job_started(THIRTY_DAYS_SECS), None), 2_592_000);
        assert_close(
            apy_of(&[EARNED; 12], Take::ZERO, true, span.secs()).net,
            EARNER_NET_OVER_30_DAYS,
        );
    }

    #[test]
    fn a_job_with_a_short_history_covers_only_its_history() {
        assert_eq!(covered_secs(job_started(43_200), None), 43_200);
        assert_eq!(covered_secs(job_started(WEEK_SECS), None), 604_800);
        assert_eq!(covered_secs(job_started(0), None), 0);

        let started_after_the_anchor = JobStart {
            block: BlockNumber::new(1_000),
            ts: at(ANCHOR_SECS + 12),
        };
        assert_eq!(covered_secs(started_after_the_anchor, None), 0);

        let half_a_second_later = Timestamp(DateTime::from_timestamp_millis(500).unwrap());
        let span = Span {
            since: half_a_second_later,
            until: at(12),
        };
        assert_eq!(span.secs(), 11);
    }

    #[test]
    fn a_subnet_registered_after_the_job_started_is_covered_from_its_registration() {
        let forty_days = 40 * 86_400;
        let registered_10_days_ago = Registered {
            block: BlockNumber::new(1_001),
            seen_ts: before_anchor(TEN_DAYS_SECS),
        };

        let span = Span::covered(
            at(ANCHOR_SECS),
            job_started(forty_days),
            Some(registered_10_days_ago),
        );

        assert_eq!(span.since, before_anchor(TEN_DAYS_SECS));
        assert_eq!(span.secs(), 864_000);
        assert_close(
            apy_of(&[EARNED; 12], Take::ZERO, true, span.secs()).net,
            EARNER_NET_OVER_10_DAYS,
        );

        let registered_35_days_ago = Registered {
            block: BlockNumber::new(1_001),
            seen_ts: before_anchor(35 * 86_400),
        };
        assert_eq!(
            covered_secs(job_started(forty_days), Some(registered_35_days_ago)),
            2_592_000
        );
        let registered_half_a_day_ago = Registered {
            block: BlockNumber::new(1_001),
            seen_ts: before_anchor(43_200),
        };
        assert_eq!(
            covered_secs(job_started(forty_days), Some(registered_half_a_day_ago)),
            43_200
        );
    }

    /// The job did not read the registration block of such a subnet, so `seen_ts` is the time
    /// of a later block and says nothing about the subnet's age.
    #[test]
    fn a_subnet_registered_at_or_before_the_jobs_start_block_is_covered_from_the_jobs_start() {
        let ten_days = job_started(TEN_DAYS_SECS);
        let seen_a_day_ago = |block: u32| Registered {
            block: BlockNumber::new(block),
            seen_ts: before_anchor(86_400),
        };

        assert_eq!(covered_secs(ten_days, Some(seen_a_day_ago(1_000))), 864_000);
        assert_eq!(covered_secs(ten_days, Some(seen_a_day_ago(7))), 864_000);
        assert_eq!(covered_secs(ten_days, Some(seen_a_day_ago(1_001))), 86_400);
    }

    #[test]
    fn apy_root_apr_closed_form() {
        // Interval `i` accrues `i × (2^22 + 1) / 2^32` shares per rao at a price of `1 − 0.05 i`,
        // so the 10 days yield `35.75 × (2^22 + 1) / 2^32` and a year yields 36.525 times that.
        // A rate difference taken in `f64` loses the `+ 1` next to 2^70 and gives 1.2751647949.
        // The whole accrual valued at the last price gives 0.9808962300.
        let falling_price = daily_fund(falling_prices());
        assert_ten_places(apr_of(&falling_price), 1.275_165_098_944_853_5);

        assert_ten_places(apr_of(&steady_week()), STEADY_APR);

        let falling_rate = basket(6_000, (0..102).map(|i| (ALPHA, ALPHA, -300_000 * i)));
        assert_ten_places(apr_of(&falling_rate), -0.367_378_816_008_567_8);

        let whole = root_apr(&RootWindow::of(&steady_week()).unwrap(), 606_000);
        assert_eq!(whole.kind, YieldKind::Apr);
        assert_eq!(whole.gross, None);
        assert_eq!((whole.window_secs, whole.points), (606_000, 102));
    }

    /// The fund accrues over the 606,000 seconds its snapshots span. Over a longer covered span
    /// the same accrual is a lower rate.
    #[test]
    fn the_root_apr_is_annualized_over_the_covered_span() {
        let fund = steady_week();

        assert_ten_places(apr_over(&fund, 606_000), STEADY_APR);
        assert_ten_places(apr_over(&fund, WEEK_SECS), 0.100_517_954_145_159_04);
        assert_ten_places(apr_over(&fund, THIRTY_DAYS_SECS), 0.023_454_189_300_537_11);
    }

    /// 12 snapshots are over the minimum of points. The span decides.
    #[test]
    fn a_span_under_7_days_gives_no_root_apr_and_still_reports_the_span_and_the_points() {
        let twelve = RootWindow::of(&steady(12)).unwrap();

        let own_span = root_apr(&twelve, 66_000);
        let a_second_short = root_apr(&twelve, MIN_SPAN_SECS - 1);
        let a_week = root_apr(&twelve, MIN_SPAN_SECS);

        assert_eq!(values(own_span), NULL);
        assert_eq!((own_span.window_secs, own_span.points), (66_000, 12));
        assert_eq!(values(a_second_short), NULL);
        assert_eq!(values(root_apr(&twelve, 0)), NULL);
        // 11 intervals of `2^-16 × 1.25` over 7 days.
        assert_ten_places(a_week.net, 0.010_947_499_956_403_46);
    }

    #[test]
    fn apy_root_apr_null_rules() {
        let with = |i: usize, change: fn(&mut BasketPoint)| {
            let mut points = steady_week();
            change(&mut points[i]);
            points
        };

        let mut dust_redemption = falling_prices();
        for price in dust_redemption.iter_mut().skip(8) {
            *price *= 50.0;
        }
        assert_eq!(apr_of(&daily_fund(dust_redemption)), None);

        let mut emptied_mid_window = daily_fund(falling_prices());
        emptied_mid_window[5].shares = 0;
        emptied_mid_window[5].nav_tao = Rao::new(0);
        assert_eq!(apr_of(&emptied_mid_window), None);

        let mut zero_nav_mid_window = falling_prices();
        zero_nav_mid_window[5] = 0.0;
        assert_eq!(apr_of(&daily_fund(zero_nav_mid_window)), None);

        assert_eq!(apr_over(&[], WEEK_SECS), None);
        assert_eq!(apr_over(&steady(9), WEEK_SECS), None);
        // 9 intervals of `2^-16 × 1.25` over 7 days.
        assert_ten_places(apr_over(&steady(10), WEEK_SECS), 0.008_957_045_418_875_558);

        for i in [0, 5, 101] {
            assert_eq!(apr_of(&with(i, |p| p.shares = 0)), None, "row {i}");
            assert_eq!(
                apr_of(&with(i, |p| p.nav_tao = Rao::new(0))),
                None,
                "row {i}"
            );
        }

        let price_triples = with(5, |p| p.nav_tao = Rao::new(p.nav_tao.get() * 3));
        assert_eq!(apr_of(&price_triples), None);
        let price_drops_to_a_third = with(5, |p| p.shares *= 3);
        assert_eq!(apr_of(&price_drops_to_a_third), None);
        let price_just_over_doubles = with(101, |p| p.nav_tao = Rao::new(p.nav_tao.get() * 2 + 1));
        assert_eq!(apr_of(&price_just_over_doubles), None);
        // The last interval is then valued at 2.5, so the yield is `(100 × 1.25 + 2.5) / 101`
        // of the steady one.
        let price_doubles = with(101, |p| p.nav_tao = Rao::new(p.nav_tao.get() * 2));
        assert_ten_places(apr_of(&price_doubles), STEADY_APR * 127.5 / 126.25);

        let rate_delta_overflows = with(5, |p| p.rate_bits = i128::MIN);
        assert_eq!(apr_of(&rate_delta_overflows), None);
    }

    proptest! {
        #[test]
        fn apy_epoch_apy_is_finite_or_null(
            yields in prop::collection::vec((any::<u64>(), any::<u64>()), 0..40),
            raw_take in any::<u16>(),
            measurable in any::<bool>(),
            window_secs in 0..=THIRTY_DAYS_SECS,
        ) {
            let yields: Vec<EpochYield> = yields
                .into_iter()
                .map(|(dividend, stake_at_epoch)| EpochYield { dividend: Alpha::new(dividend), stake_at_epoch: Alpha::new(stake_at_epoch) })
                .collect();
            let apy = apy_of(&yields, take(raw_take), measurable, window_secs);
            prop_assert!(apy.net.is_none_or(f64::is_finite), "{apy:?}");
            prop_assert!(apy.gross.is_none_or(f64::is_finite), "{apy:?}");
            prop_assert!(window_secs >= MIN_SPAN_SECS || values(apy) == NULL, "{apy:?}");
        }

        #[test]
        fn apy_root_apr_is_finite_or_null(
            rows in prop::collection::vec(
                (0..20_000_i64, ALPHA..=2 * ALPHA, -(1_i128 << 126)..1 << 126),
                0..30,
            ),
            window_secs in 0..=THIRTY_DAYS_SECS,
        ) {
            // The prices stay within a step of 2 and the rate deltas within an `i128`, so a
            // window of 10 or more snapshots reaches the arithmetic.
            let mut secs = 1_762_000_000_i64;
            let points: Vec<BasketPoint> = rows
                .into_iter()
                .map(|(gap, nav_tao, rate_bits)| {
                    secs = secs.saturating_add(gap);
                    BasketPoint { ts: at(secs), nav_tao: Rao::new(nav_tao), shares: ALPHA, rate_bits }
                })
                .collect();
            let apr = apr_over(&points, window_secs);
            prop_assert!(apr.is_none_or(f64::is_finite), "{apr:?}");
            prop_assert!(window_secs >= MIN_SPAN_SECS || apr.is_none(), "{apr:?}");
        }
    }
}

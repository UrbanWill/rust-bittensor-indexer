//! The epoch APY and the root APR of a validator's stake.

use crate::Timestamp;
use chrono::{DateTime, TimeDelta, Utc};
use std::num::NonZeroU64;

const YEAR_SECS: f64 = 365.25 * 86_400.0;

/// How far back a yield looks.
const THIRTY_DAYS_SECS: u64 = 30 * 86_400;

/// The fewest earning epochs, or basket snapshots, a yield is computed from.
const MIN_POINTS: u64 = 10;

/// The largest share price step between two snapshots that still gives a root APR.
const MAX_PRICE_STEP: f64 = 2.0;

/// One whole unit in the raw bits of an `I96F32`.
const I96F32_ONE: f64 = (1_u64 << 32) as f64;

/// One hotkey's dividend at one epoch of a subnet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpochYield {
    /// The dividend, in raw alpha.
    pub dividend: u64,
    /// The hotkey's alpha at the epoch.
    pub stake_at_epoch: u64,
}

/// The sums over one hotkey's earning epochs on one subnet in the 30 days before the anchor. An
/// epoch earns when its dividend is above 0. A hotkey with no earning epoch has no sums.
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
    /// validator's take as a fraction of 1. `None` when no epoch earned.
    pub fn of(epochs: &[EpochYield], take: f64) -> Option<EpochSums> {
        let earned = epochs.iter().filter(|epoch| epoch.dividend > 0);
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
    /// The validator's take as a fraction of 1, or 0 when the hotkey has no validator row.
    pub take: f64,
    /// Whether the subnet's epochs in those 30 days, from all hotkeys, fall on at least 10
    /// distinct times.
    pub measurable: bool,
    /// The seconds the yields are annualized over, from [`window_secs`].
    pub window_secs: u64,
}

/// A hotkey's 30-day APY on one subnet, as fractions, so 0.59 means 59%.
///
/// `None` means there is not enough data. `Some(0.0)` means the hotkey earned nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Apy {
    /// The yield a nominator receives, after the validator's take.
    pub net: Option<f64>,
    /// The yield before the validator's take.
    pub gross: Option<f64>,
}

/// Compounds a window's per-epoch yields and annualizes them, as the squid does.
///
/// With 10 or more earning epochs, net is `exp(Σ ln(1 + y))^(Y / W) − 1`, where `y` is
/// `dividend / stake_at_epoch`, `Y` is the seconds in 365.25 days, and `W` is `window_secs`.
/// Gross divides each `y` by `1 − take` first. With no earning epoch on a measurable subnet,
/// both are 0, whatever the window. In every other case both are `None`.
///
/// A window of 0 seconds gives `None` for a hotkey with 10 or more earning epochs, as the
/// squid's `NULLIF` does. Gross is `None` at a take of 1 or more, and a value that is not finite
/// is `None`. For a hotkey that earned, the squid's SQL raises `division by zero` at such a take
/// and `value out of range: overflow` for such a value.
pub fn epoch_apy(w: &EpochWindow) -> Apy {
    Apy {
        net: annualized(w, |earned| Some(earned.log_growth)),
        gross: (w.take < 1.0)
            .then(|| annualized(w, |earned| earned.log_growth_gross))
            .flatten(),
    }
}

/// Whether this window is one that D29 names. The squid's SQL raises an error on it, which
/// fails the squid's whole route with a 500, where ours answers the route with a null for the
/// value.
///
/// D29 names two cases, both from 10 earning epochs on. At a take of 1 or more, the squid's
/// gross yield divides by `1 − take`, which raises `division by zero` whatever the window. With
/// a window above 0 seconds, a compounded value that is not finite, net or gross, raises
/// `value out of range: overflow`. `epoch_apy` answers `None` for such a value, and under these
/// conditions for nothing else.
pub fn squid_sql_fails(w: &EpochWindow) -> bool {
    if w.earned
        .is_none_or(|earned| earned.epochs.get() < MIN_POINTS)
    {
        return false;
    }
    if w.take >= 1.0 {
        return true;
    }
    if w.window_secs == 0 {
        return false;
    }
    let apy = epoch_apy(w);

    apy.net.is_none() || apy.gross.is_none()
}

/// Returns the annualized yield of the window, compounded from the sum that `log_growth` picks.
fn annualized(w: &EpochWindow, log_growth: impl FnOnce(&EpochSums) -> Option<f64>) -> Option<f64> {
    let Some(earned) = &w.earned else {
        return w.measurable.then_some(0.0);
    };
    if earned.epochs.get() < MIN_POINTS || w.window_secs == 0 {
        return None;
    }

    let apy = log_growth(earned)?
        .exp()
        .powf(YEAR_SECS / w.window_secs as f64)
        - 1.0;
    apy.is_finite().then_some(apy)
}

fn epoch_yield(epoch: &EpochYield) -> f64 {
    if epoch.stake_at_epoch == 0 {
        0.0
    } else {
        epoch.dividend as f64 / epoch.stake_at_epoch as f64
    }
}

/// Returns the whole seconds an epoch APY is annualized over, from the later of `first` and
/// `anchor − 30 days` to `anchor`.
///
/// `anchor` is the `last_block_ts` of the `epochs` checkpoint. `first` is the time of the
/// subnet's earliest epoch, so a new subnet is not diluted by the days before it existed. A
/// `first` at or after `anchor` gives 0.
pub fn window_secs(anchor: Timestamp, first: Timestamp) -> u64 {
    let since_first = anchor.0.signed_duration_since(first.0).num_seconds();
    u64::try_from(since_first)
        .unwrap_or(0)
        .min(THIRTY_DAYS_SECS)
}

/// Returns the start of the 30 days a yield looks back from `anchor`. A row counts when its time
/// is after it.
pub fn window_start(anchor: Timestamp) -> Timestamp {
    let start = anchor
        .0
        .checked_sub_signed(TimeDelta::days(30))
        .unwrap_or(DateTime::<Utc>::MIN_UTC);
    Timestamp(start)
}

/// One basket snapshot of a validator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BasketPoint {
    /// The time of the snapshot's block.
    pub ts: Timestamp,
    /// The basket's net asset value, in rao.
    pub nav_tao: u64,
    /// The shares root stakers own.
    pub shares: u64,
    /// The raw bits of the `I96F32` `BasketRate`.
    pub rate_bits: i128,
}

/// The sums over a validator's basket snapshots in the 30 days before the `baskets` checkpoint.
/// A snapshot is priced when it has shares and a NAV above 0. Its share price is then
/// `nav_tao / shares`.
///
/// The store computes them in SQL, so that a request reads one row and not every snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RootWindow {
    /// How many snapshots the window holds.
    pub snapshots: u64,
    /// How many of them are priced.
    pub priced: u64,
    /// The largest step of the share price from one snapshot to the next, as the larger price
    /// over the smaller. It counts the steps between two priced snapshots, and is 1 when the
    /// window has none.
    pub max_price_step: f64,
    /// The seconds from the first snapshot to the last.
    pub span_secs: f64,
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
        let span_ms = match (points.first(), points.last()) {
            (Some(first), Some(last)) => last
                .ts
                .0
                .signed_duration_since(first.ts.0)
                .num_milliseconds(),
            _ => 0,
        };

        Some(RootWindow {
            snapshots: points.len() as u64,
            priced: points.iter().filter_map(share_price).count() as u64,
            max_price_step,
            span_secs: span_ms as f64 / 1_000.0,
            window_yield,
        })
    }
}

fn share_price(point: &BasketPoint) -> Option<f64> {
    (point.shares > 0 && point.nav_tao > 0).then(|| point.nav_tao as f64 / point.shares as f64)
}

/// Returns the simple annual rate a validator's root stakers earned, as a fraction, or `None`
/// when the snapshots cannot give one.
///
/// Each interval's new shares per rao are valued at the share price of the snapshot that ends
/// the interval. The sum is annualized over the time from the first snapshot to the last.
///
/// The result is `None` with fewer than 10 snapshots, with a snapshot that has no shares or no
/// NAV, with a share price that more than doubles or halves between two snapshots, and when the
/// first and the last snapshot share one time.
pub fn root_apr(w: &RootWindow) -> Option<f64> {
    let measured = w.snapshots >= MIN_POINTS
        && w.priced == w.snapshots
        && w.max_price_step <= MAX_PRICE_STEP
        && w.span_secs > 0.0;
    let apr = w.window_yield * YEAR_SECS / w.span_secs;

    (measured && apr.is_finite()).then_some(apr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const HALF_DAY_SECS: u64 = 43_200;
    const ALPHA: u64 = 1_000_000_000_000;

    /// The squid test's dividend row: 1 on a stake of 1,000.
    const EARNED: EpochYield = EpochYield {
        dividend: 1,
        stake_at_epoch: 1_000,
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp(DateTime::from_timestamp(secs, 0).unwrap())
    }

    fn take(raw: u16) -> f64 {
        f64::from(raw) / 65_535.0
    }

    fn apy_of(yields: &[EpochYield], take: f64, measurable: bool, window_secs: u64) -> Apy {
        epoch_apy(&EpochWindow {
            earned: EpochSums::of(yields, take),
            take,
            measurable,
            window_secs,
        })
    }

    fn apr_of(points: &[BasketPoint]) -> Option<f64> {
        root_apr(&RootWindow::of(points)?)
    }

    /// Ten epochs with a different dividend and stake each.
    fn mixed_epochs() -> Vec<EpochYield> {
        (1_200_000..)
            .step_by(37_000)
            .zip((9_000_000_000..).step_by(250_000_000))
            .take(10)
            .map(|(dividend, stake_at_epoch)| EpochYield {
                dividend,
                stake_at_epoch,
            })
            .collect()
    }

    /// `want` is the exact value of the formula. The `f64` sum of `ln(1 + y)` rounds each term,
    /// and the annualizing power multiplies that error, to a relative 1e-12 for the squid test's
    /// earner. The squid's `float8` SQL rounds the same way.
    #[track_caller]
    fn assert_close(got: Option<f64>, want: f64) {
        let got = got.expect("a value");
        assert!(got.is_finite(), "{got}");
        assert!(
            (got - want).abs() <= 1e-10 * want.abs().max(1.0),
            "{got} is not {want}"
        );
    }

    /// Passes when the two agree to 10 decimal places, as the squid's `toBeCloseTo(_, 10)` does.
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
                nav_tao,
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

    /// The annual rate of `steady`: `2^-16 × 1.25 × 31,557,600 / 6,000`.
    const STEADY_APR: f64 = 13_149.0 / 131_072.0;

    /// The squid test's share prices, which fall from 1 by 0.05 per snapshot.
    fn falling_prices() -> [f64; 11] {
        std::array::from_fn(|i| 1.0 - 0.05 * i as f64)
    }

    /// The squid test's fund: daily snapshots of 10^12 shares at `share_prices`, with a rate
    /// that starts at 2^70 bits and grows by `i × (2^22 + 1)` bits in interval `i`.
    fn squid_fund(share_prices: [f64; 11]) -> Vec<BasketPoint> {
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

    const ZERO: Apy = Apy {
        net: Some(0.0),
        gross: Some(0.0),
    };
    const NULL: Apy = Apy {
        net: None,
        gross: None,
    };

    /// `1.001^8766 − 1`: the squid test's earner has 12 hourly epochs of 0.1% on a subnet 12
    /// hours old, so `Y / W` is 730.5.
    const EARNER_NET: f64 = 6_383.445_495_408_301;

    #[test]
    fn apy_matches_each_case_of_the_table() {
        let earner = [EARNED; 12];
        let (measurable, young) = (true, false);

        let ten_or_more = apy_of(&earner, 0.0, measurable, HALF_DAY_SECS);
        assert_close(ten_or_more.net, EARNER_NET);
        assert_close(ten_or_more.gross, EARNER_NET);

        // Gross compounds `y / (1 − take)` per epoch, so it is not net over `1 − take`.
        let with_take = apy_of(&earner, take(11_796), measurable, HALF_DAY_SECS);
        assert_close(with_take.net, EARNER_NET);
        assert_close(with_take.gross, 43_636.456_289_401_83);

        let mixed = mixed_epochs();
        let thirty_days = apy_of(&mixed, take(11_796), young, THIRTY_DAYS_SECS);
        assert_close(thirty_days.net, 0.016_558_169_267_574_68);
        assert_close(thirty_days.gross, 0.020_229_013_617_652_98);
        let seven_days = apy_of(&mixed, 0.0, young, 604_800);
        assert_close(seven_days.net, 0.072_918_467_292_416_39);

        let no_stake = [EpochYield {
            dividend: 5,
            stake_at_epoch: 0,
        }; 10];
        assert_eq!(apy_of(&no_stake, 0.0, young, HALF_DAY_SECS), ZERO);

        // At a take of 100% the squid's SQL divides by zero for a hotkey that earned.
        let earner_at_full_take = apy_of(&earner, take(65_535), measurable, HALF_DAY_SECS);
        assert_close(earner_at_full_take.net, EARNER_NET);
        assert_eq!(earner_at_full_take.gross, None);
        let idle_at_full_take = apy_of(&[], take(65_535), measurable, HALF_DAY_SECS);
        assert_eq!(
            idle_at_full_take,
            Apy {
                net: Some(0.0),
                gross: None
            }
        );

        let idle = apy_of(&[], 0.0, measurable, HALF_DAY_SECS);
        assert_eq!(idle, ZERO);

        let sparse = apy_of(&[EARNED; 3], 0.0, measurable, HALF_DAY_SECS);
        assert_eq!(sparse, NULL);
    }

    #[test]
    fn apy_null_rules() {
        let earner = [EARNED; 12];
        let (measurable, young) = (true, false);

        for n in 1..=9 {
            let few = vec![EARNED; n];
            assert_eq!(apy_of(&few, 0.0, measurable, HALF_DAY_SECS), NULL, "{n}");
            assert_eq!(apy_of(&few, 0.0, young, HALF_DAY_SECS), NULL, "{n}");
        }

        let idle_on_young_subnet = apy_of(&[], 0.0, young, HALF_DAY_SECS);
        assert_eq!(idle_on_young_subnet, NULL);

        let unpaid = EpochYield {
            dividend: 0,
            stake_at_epoch: 1_000,
        };
        let mut nine_paid = vec![EARNED; 9];
        nine_paid.extend([unpaid; 3]);
        assert_eq!(apy_of(&nine_paid, 0.0, measurable, HALF_DAY_SECS), NULL);
        assert_eq!(apy_of(&[unpaid; 12], 0.0, measurable, HALF_DAY_SECS), ZERO);

        // The squid's `NULLIF` nulls the annualizing power. Its idle branch never reads the
        // window.
        let no_window = 0;
        assert_eq!(apy_of(&earner, 0.0, measurable, no_window), NULL);
        assert_eq!(apy_of(&[], 0.0, measurable, no_window), ZERO);
        assert_eq!(apy_of(&[], 0.0, young, no_window), NULL);

        // The squid's SQL raises `value out of range: overflow` here.
        let overflowing = [EpochYield {
            dividend: u64::MAX,
            stake_at_epoch: 1,
        }; 10];
        assert_eq!(apy_of(&overflowing, 0.0, measurable, HALF_DAY_SECS), NULL);

        // Just under a take of 100%, only the gross yields are large enough to overflow.
        let gross_overflows = apy_of(&earner, take(65_534), measurable, HALF_DAY_SECS);
        assert_close(gross_overflows.net, EARNER_NET);
        assert_eq!(gross_overflows.gross, None);
    }

    fn squid_fails_on(yields: &[EpochYield], take: f64, window_secs: u64) -> bool {
        squid_sql_fails(&EpochWindow {
            earned: EpochSums::of(yields, take),
            take,
            measurable: true,
            window_secs,
        })
    }

    #[test]
    fn apy_squid_sql_fails_at_a_full_take_from_10_earning_epochs() {
        assert!(squid_fails_on(&[EARNED; 10], take(65_535), HALF_DAY_SECS));
        assert!(!squid_fails_on(&[EARNED; 9], take(65_535), HALF_DAY_SECS));
        // The division comes before the window is read.
        assert!(squid_fails_on(&[EARNED; 10], take(65_535), 0));
    }

    #[test]
    fn apy_squid_sql_fails_on_a_compounded_value_that_overflows() {
        let overflowing = EpochYield {
            dividend: u64::MAX,
            stake_at_epoch: 1,
        };

        assert!(squid_fails_on(&[overflowing; 10], 0.0, HALF_DAY_SECS));
        assert!(!squid_fails_on(&[overflowing; 9], 0.0, HALF_DAY_SECS));
        // Just under a take of 100%, only the gross value overflows.
        assert!(squid_fails_on(&[EARNED; 12], take(65_534), HALF_DAY_SECS));
        // The squid's `NULLIF` nulls the power of a window of 0 seconds before it can overflow.
        assert!(!squid_fails_on(&[overflowing; 10], 0.0, 0));
    }

    #[test]
    fn apy_squid_sql_computes_an_ordinary_window_and_one_with_no_earning_epoch() {
        assert!(!squid_fails_on(&[EARNED; 12], 0.0, HALF_DAY_SECS));
        assert!(!squid_fails_on(
            &mixed_epochs(),
            take(11_796),
            THIRTY_DAYS_SECS
        ));
        assert!(!squid_fails_on(&[], 0.0, HALF_DAY_SECS));
        assert!(!squid_fails_on(&[], take(65_535), HALF_DAY_SECS));
    }

    #[test]
    fn apy_window_secs_spans_the_later_of_the_first_epoch_and_30_days() {
        let anchor = at(1_762_000_000);
        let before = |secs: i64| at(1_762_000_000 - secs);

        assert_eq!(window_secs(anchor, before(43_200)), 43_200);
        assert_eq!(window_secs(anchor, before(2_592_000)), 2_592_000);
        assert_eq!(window_secs(anchor, before(40 * 86_400)), 2_592_000);
        assert_eq!(window_secs(anchor, anchor), 0);
        assert_eq!(window_secs(anchor, before(-12)), 0);

        let half_a_second_later = Timestamp(DateTime::from_timestamp_millis(500).unwrap());
        assert_eq!(window_secs(at(12), half_a_second_later), 11);
    }

    #[test]
    fn apy_window_start_is_30_days_before_the_anchor() {
        let anchor = at(1_762_000_000);

        assert_eq!(window_start(anchor), at(1_762_000_000 - 2_592_000));
        assert_eq!(window_secs(anchor, window_start(anchor)), 2_592_000);
        assert_eq!(
            window_start(Timestamp(DateTime::<Utc>::MIN_UTC)),
            Timestamp(DateTime::<Utc>::MIN_UTC)
        );
    }

    #[test]
    fn apy_root_apr_closed_form() {
        // Interval `i` accrues `i × (2^22 + 1) / 2^32` shares per rao at a price of `1 − 0.05 i`,
        // so the 10 days yield `35.75 × (2^22 + 1) / 2^32` and a year yields 36.525 times that.
        // A rate difference taken in `f64` loses the `+ 1` next to 2^70 and gives 1.2751647949.
        // The whole accrual valued at the last price gives 0.9808962300.
        let falling_price = squid_fund(falling_prices());
        assert_ten_places(apr_of(&falling_price), 1.275_165_098_944_853_5);

        assert_ten_places(apr_of(&steady(12)), STEADY_APR);

        let falling_rate = basket(6_000, (0..10).map(|i| (ALPHA, ALPHA, -300_000 * i)));
        assert_ten_places(apr_of(&falling_rate), -0.367_378_816_008_567_8);
    }

    #[test]
    fn apy_root_apr_null_rules() {
        let with = |i: usize, change: fn(&mut BasketPoint)| {
            let mut points = steady(12);
            change(&mut points[i]);
            points
        };

        let mut dust_redemption = falling_prices();
        for price in dust_redemption.iter_mut().skip(8) {
            *price *= 50.0;
        }
        assert_eq!(apr_of(&squid_fund(dust_redemption)), None);

        let mut emptied_mid_window = squid_fund(falling_prices());
        emptied_mid_window[5].shares = 0;
        emptied_mid_window[5].nav_tao = 0;
        assert_eq!(apr_of(&emptied_mid_window), None);

        let mut zero_nav_mid_window = falling_prices();
        zero_nav_mid_window[5] = 0.0;
        assert_eq!(apr_of(&squid_fund(zero_nav_mid_window)), None);

        assert_eq!(apr_of(&[]), None);
        assert_eq!(apr_of(&steady(9)), None);
        assert_ten_places(apr_of(&steady(10)), STEADY_APR);

        for i in [0, 5, 11] {
            assert_eq!(apr_of(&with(i, |p| p.shares = 0)), None, "row {i}");
            assert_eq!(apr_of(&with(i, |p| p.nav_tao = 0)), None, "row {i}");
        }

        let price_triples = with(5, |p| p.nav_tao *= 3);
        assert_eq!(apr_of(&price_triples), None);
        let price_drops_to_a_third = with(5, |p| p.shares *= 3);
        assert_eq!(apr_of(&price_drops_to_a_third), None);
        let price_just_over_doubles = with(11, |p| p.nav_tao = p.nav_tao * 2 + 1);
        assert_eq!(apr_of(&price_just_over_doubles), None);
        // The last interval is then valued at 2.5, so the yield is `(10 × 1.25 + 2.5) / 11` of
        // the steady one.
        let price_doubles = with(11, |p| p.nav_tao *= 2);
        assert_ten_places(apr_of(&price_doubles), STEADY_APR * 15.0 / 13.75);

        let mut one_instant = steady(12);
        for point in &mut one_instant {
            point.ts = at(1_762_000_000);
        }
        assert_eq!(apr_of(&one_instant), None);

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
                .map(|(dividend, stake_at_epoch)| EpochYield { dividend, stake_at_epoch })
                .collect();
            let apy = apy_of(&yields, take(raw_take), measurable, window_secs);
            prop_assert!(apy.net.is_none_or(f64::is_finite), "{apy:?}");
            prop_assert!(apy.gross.is_none_or(f64::is_finite), "{apy:?}");
        }

        #[test]
        fn apy_root_apr_is_finite_or_null(
            rows in prop::collection::vec(
                (0..20_000_i64, ALPHA..=2 * ALPHA, -(1_i128 << 126)..1 << 126),
                0..30,
            ),
        ) {
            // The prices stay within a step of 2 and the rate deltas within an `i128`, so a
            // window of 10 or more snapshots reaches the arithmetic.
            let mut secs = 1_762_000_000_i64;
            let points: Vec<BasketPoint> = rows
                .into_iter()
                .map(|(gap, nav_tao, rate_bits)| {
                    secs = secs.saturating_add(gap);
                    BasketPoint { ts: at(secs), nav_tao, shares: ALPHA, rate_bits }
                })
                .collect();
            let apr = apr_of(&points);
            prop_assert!(apr.is_none_or(f64::is_finite), "{apr:?}");
        }
    }
}

#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The epoch APY and the root APR, from rows that `bt_test_support::apy` sums as the store's SQL
//! does.

use bt_domain::{
    Alpha, BlockNumber, EpochWindow, JobStart, Rao, Registered, Span, Take, Timestamp, ToF64,
    Yield, YieldKind, epoch_apy, root_apr,
};
use bt_test_support::apy::{BasketPoint, EpochYield, epoch_sums, root_window};
use chrono::DateTime;

/// The shortest covered span a yield is annualized over.
const MIN_SPAN_SECS: u64 = 7 * 86_400;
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
        earned: epoch_sums(yields, take),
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
    root_apr(&root_window(points)?, window_secs).net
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
fn basket(step_secs: usize, rows: impl IntoIterator<Item = (u64, u64, i128)>) -> Vec<BasketPoint> {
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
    std::array::from_fn(|i| 1.0 - 0.05 * i.to_f64())
}

/// A fund over 10 days: daily snapshots of 10^12 shares at `share_prices`, with a rate that
/// starts at 2^70 bits and grows by `i × (2^22 + 1)` bits in interval `i`.
fn daily_fund(share_prices: [f64; 11]) -> Vec<BasketPoint> {
    let rates = (0..).step_by(4_194_305).scan(1_i128 << 70, |rate, delta| {
        *rate = rate.checked_add(delta)?;
        Some(*rate)
    });
    #[expect(
        clippy::as_conversions,
        reason = "each price is from 0 to 50, so the rounded product is a whole number below 2^53"
    )]
    let navs = share_prices.map(|price| (price * ALPHA.to_f64()).round() as u64);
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

    let whole = root_apr(&root_window(&steady_week()).unwrap(), 606_000);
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
    let twelve = root_window(&steady(12)).unwrap();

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

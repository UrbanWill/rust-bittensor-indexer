//! The epoch APY and the root APR of a validator's stake, and the span of chain time each is
//! measured over.

use crate::{BlockNumber, Take, Timestamp, ToF64};
use chrono::{DateTime, TimeDelta, Utc};
use std::num::NonZeroU64;

const YEAR_SECS: f64 = 365.25 * 86_400.0;

/// The shortest covered span a yield is annualized over. A shorter span gives no value, because
/// a few hours of dividends say little about a year.
pub(crate) const MIN_SPAN_SECS: u64 = 7 * 86_400;

/// The fewest earning epochs, or basket snapshots, a yield is computed from. Also the fewest
/// epochs of a subnet that make it measurable, so that a hotkey with no earning epoch earned 0.
/// With fewer points, one epoch or one snapshot sets the yield of a year.
const MIN_POINTS: u64 = 10;

/// The largest share price step between two snapshots that still gives a root APR.
const MAX_PRICE_STEP: f64 = 2.0;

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
        .powf(YEAR_SECS / w.window_secs.to_f64())
        - 1.0;
    apy.is_finite().then_some(apy)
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
    let apr = w.window_yield * YEAR_SECS / window_secs.to_f64();

    Yield {
        kind: YieldKind::Apr,
        net: (measured && apr.is_finite()).then_some(apr),
        gross: None,
        window_secs,
        points: w.snapshots,
    }
}

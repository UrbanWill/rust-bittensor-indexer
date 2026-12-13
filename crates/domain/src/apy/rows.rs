//! What the store computes in SQL for an APY or an APR, computed in Rust from the rows, for a
//! test that has the rows.

use super::{EpochSums, RootWindow};
use crate::{Alpha, Rao, Take, Timestamp, ToF64};
use std::num::NonZeroU64;

/// One whole unit in the raw bits of an `I96F32`, 2^32.
const I96F32_ONE: f64 = 4_294_967_296.0;

/// One hotkey's dividend at one epoch of a subnet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpochYield {
    /// The dividend.
    pub dividend: Alpha,
    /// The hotkey's alpha at the epoch.
    pub stake_at_epoch: Alpha,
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
            epochs: NonZeroU64::new(u64::try_from(earned.clone().count()).ok()?)?,
            log_growth: log_growth(1.0),
            log_growth_gross: (take < 1.0).then(|| log_growth(1.0 - take)),
        })
    }
}

fn epoch_yield(epoch: &EpochYield) -> f64 {
    if epoch.stake_at_epoch == Alpha::ZERO {
        0.0
    } else {
        epoch.dividend.get().to_f64() / epoch.stake_at_epoch.get().to_f64()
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
            let rate_delta = point.rate_bits.checked_sub(prev.rate_bits)?.to_f64() / I96F32_ONE;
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
            snapshots: u64::try_from(points.len()).ok()?,
            priced: u64::try_from(points.iter().filter_map(share_price).count()).ok()?,
            max_price_step,
            window_yield,
        })
    }
}

fn share_price(point: &BasketPoint) -> Option<f64> {
    (point.shares > 0 && point.nav_tao > Rao::new(0))
        .then(|| point.nav_tao.get().to_f64() / point.shares.to_f64())
}

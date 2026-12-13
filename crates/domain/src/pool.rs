//! The numbers of a pool in `GET /v1/subnets`, and the TAO value of an amount of alpha.

use crate::{Alpha, Rao, RaoSum, ToF64};
use std::num::NonZeroU128;

/// Returns the TAO value of `alpha` at `price`, the rao one whole alpha costs, which is
/// `price × alpha / 10^9`, floored. The product of two `u64` values always fits a `u128`.
pub fn alpha_value(price: Rao, alpha: Alpha) -> RaoSum {
    let raw_per_alpha = const { NonZeroU128::new(1_000_000_000).unwrap() };

    RaoSum::new(u128::from(price.get()).strict_mul(u128::from(alpha.get())) / raw_per_alpha)
}

/// Returns the change from the `old` price to the `cur` price as the ratio `(cur − old) / old`,
/// so a fall to a third is `-0.6666666666666666`. `None` when there is no `old` price or it is 0.
///
/// The subtraction runs on the integers, and one `f64` division follows. While both prices are
/// below 2^53 rao per alpha, which is 9,007,199 TAO per alpha, both operands convert to `f64`
/// exactly, so the result is the `f64` nearest the exact ratio. Above that each operand rounds
/// once as well, and the relative error stays below 2^-51.
pub fn price_change_1d(cur: Rao, old: Option<Rao>) -> Option<f64> {
    let (cur, old) = (cur.get(), old?.get());
    if old == 0 {
        return None;
    }
    let magnitude = cur.abs_diff(old).to_f64() / old.to_f64();

    Some(if cur < old { -magnitude } else { magnitude })
}

/// A lifetime volume that is below its value a day before. The chain only adds to the counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the lifetime volume went down from {old} to {cur}")]
pub struct VolumeWentDown {
    /// The lifetime volume now.
    pub cur: RaoSum,
    /// The lifetime volume a day before.
    pub old: RaoSum,
}

/// Returns the volume traded since the `old` lifetime volume. `None` when there is no `old`
/// volume.
pub fn volume_1d(cur: RaoSum, old: Option<RaoSum>) -> Result<Option<RaoSum>, VolumeWentDown> {
    let Some(old) = old else {
        return Ok(None);
    };

    match cur.checked_sub(old) {
        Some(traded) => Ok(Some(traded)),
        None => Err(VolumeWentDown { cur, old }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn alpha_value_is_the_price_times_the_alpha_over_10_pow_9() {
        assert_eq!(
            alpha_value(Rao::new(2_000_000_000), Alpha::new(3_000_000_000)),
            RaoSum::new(6_000_000_000)
        );
        assert_eq!(
            alpha_value(Rao::new(23_400_000), Alpha::new(4_900_000_000_000_000)),
            RaoSum::new(114_660_000_000_000)
        );
        assert_eq!(alpha_value(Rao::new(0), Alpha::new(5)), RaoSum::new(0));
        assert_eq!(alpha_value(Rao::new(5), Alpha::new(0)), RaoSum::new(0));
    }

    #[test]
    fn alpha_value_drops_the_fraction_of_a_rao() {
        assert_eq!(
            alpha_value(Rao::new(1_234_567_891), Alpha::new(1_000)),
            RaoSum::new(1_234)
        );
        assert_eq!(alpha_value(Rao::new(3), Alpha::new(7)), RaoSum::new(0));
        assert_eq!(
            alpha_value(Rao::new(1), Alpha::new(999_999_999)),
            RaoSum::new(0)
        );
        assert_eq!(
            alpha_value(Rao::new(1), Alpha::new(1_000_000_000)),
            RaoSum::new(1)
        );
    }

    #[test]
    fn alpha_value_holds_the_largest_product() {
        assert_eq!(
            alpha_value(Rao::new(u64::MAX), Alpha::new(u64::MAX)),
            RaoSum::new(340_282_366_920_938_463_426_481_119_284)
        );
    }

    #[test]
    fn price_change_of_a_rise_is_a_positive_ratio() {
        assert_eq!(price_change_1d(Rao::new(6), Some(Rao::new(3))), Some(1.0));
        assert_eq!(
            price_change_1d(Rao::new(1_001), Some(Rao::new(1_000))),
            Some(0.001)
        );
        assert_eq!(
            price_change_1d(Rao::new(4), Some(Rao::new(3))),
            Some(1.0 / 3.0)
        );
        assert_eq!(
            price_change_1d(Rao::new(u64::MAX), Some(Rao::new(1))),
            Some(u64::MAX.to_f64())
        );
    }

    #[test]
    fn price_change_of_a_fall_is_a_negative_ratio() {
        assert_eq!(
            price_change_1d(Rao::new(1), Some(Rao::new(3))),
            Some(-0.666_666_666_666_666_6)
        );
        assert_eq!(
            price_change_1d(Rao::new(999), Some(Rao::new(1_000))),
            Some(-0.001)
        );
        assert_eq!(
            price_change_1d(Rao::new(0), Some(Rao::new(u64::MAX))),
            Some(-1.0)
        );
    }

    #[test]
    fn price_change_of_an_equal_price_is_0_with_no_sign() {
        let flat = price_change_1d(Rao::new(3), Some(Rao::new(3))).unwrap();

        assert_eq!(flat, 0.0);
        assert!(flat.is_sign_positive());
    }

    #[test]
    fn price_change_is_none_without_an_old_price_and_for_an_old_price_of_0() {
        assert_eq!(price_change_1d(Rao::new(5), None), None);
        assert_eq!(price_change_1d(Rao::new(5), Some(Rao::new(0))), None);
        assert_eq!(price_change_1d(Rao::new(0), Some(Rao::new(0))), None);
    }

    /// `cur / old − 1` in `f64` gives 1.000000082740371e-9 for the first case.
    #[test]
    fn price_change_subtracts_the_integers_before_it_divides() {
        assert_eq!(
            price_change_1d(Rao::new(1_000_000_001), Some(Rao::new(1_000_000_000))),
            Some(1e-9)
        );
        assert_eq!(
            price_change_1d(Rao::new((1 << 53) - 1), Some(Rao::new(1))),
            Some(9_007_199_254_740_990.0)
        );
    }

    #[test]
    fn volume_is_the_rise_of_the_lifetime_volume() {
        assert_eq!(
            volume_1d(RaoSum::new(10), Some(RaoSum::new(4))),
            Ok(Some(RaoSum::new(6)))
        );
        assert_eq!(
            volume_1d(RaoSum::new(10), Some(RaoSum::new(0))),
            Ok(Some(RaoSum::new(10)))
        );
        assert_eq!(
            volume_1d(RaoSum::new(7), Some(RaoSum::new(7))),
            Ok(Some(RaoSum::new(0)))
        );
        assert_eq!(
            volume_1d(RaoSum::new(u128::MAX), Some(RaoSum::new(0))),
            Ok(Some(RaoSum::new(u128::MAX)))
        );
    }

    #[test]
    fn volume_is_none_without_an_old_row() {
        assert_eq!(volume_1d(RaoSum::new(10), None), Ok(None));
    }

    #[test]
    fn volume_is_an_error_that_names_both_values_when_the_counter_went_down() {
        let went_down = volume_1d(RaoSum::new(4), Some(RaoSum::new(10))).unwrap_err();

        assert_eq!(
            went_down,
            VolumeWentDown {
                cur: RaoSum::new(4),
                old: RaoSum::new(10)
            }
        );
        assert_eq!(
            went_down.to_string(),
            "the lifetime volume went down from 10 to 4"
        );
    }

    proptest! {
        #[test]
        fn the_numbers_never_panic_on_any_u64(a in any::<u64>(), b in any::<u64>()) {
            prop_assert_eq!(alpha_value(Rao::new(a), Alpha::new(b)), alpha_value(Rao::new(b), Alpha::new(a)));
            prop_assert_eq!(alpha_value(Rao::new(a), Alpha::new(1_000_000_000)), RaoSum::from(Rao::new(a)));

            let change = price_change_1d(Rao::new(a), Some(Rao::new(b)));
            prop_assert_eq!(change.is_some(), b != 0);
            prop_assert_eq!(change.is_some_and(|change| change < 0.0), a < b && b != 0);
            prop_assert_eq!(change == Some(0.0), a == b && b != 0);
            prop_assert_eq!(price_change_1d(Rao::new(a), None), None);

            let volume = volume_1d(RaoSum::from(Rao::new(a)), Some(RaoSum::from(Rao::new(b))));
            prop_assert_eq!(volume.is_err(), a < b);
            prop_assert_eq!(volume.ok().flatten(), a.checked_sub(b).map(|traded| RaoSum::from(Rao::new(traded))));
        }
    }
}

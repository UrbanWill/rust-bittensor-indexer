//! The numbers of a pool in `GET /v1/subnets`: the amount strings, and a pool's change over a day.

use std::num::NonZeroU128;

/// Prints `value / 10^SCALE` with at most `SCALE` fraction digits, trailing zeros removed.
///
/// A whole value has no decimal point, and zero is `"0"`. A `SCALE` above 38 fails the build.
fn fmt_scaled<const SCALE: u32>(value: u128) -> String {
    let divisor = const { NonZeroU128::new(10u128.pow(SCALE)).unwrap() };
    let fraction = value % divisor;
    let whole = value / divisor;
    if fraction == 0 {
        return whole.to_string();
    }
    let digits = format!("{fraction:0width$}", width = SCALE as usize);
    format!("{whole}.{}", digits.trim_end_matches('0'))
}

/// Prints an amount of rao as TAO, with at most 9 fraction digits.
pub fn rao_to_tao(rao: u64) -> String {
    fmt_scaled::<9>(u128::from(rao))
}

/// Prints `price × total_alpha / 10^9`, a market cap in rao with at most 9 fraction digits.
pub fn market_cap(price: u64, total_alpha: u64) -> String {
    fmt_scaled::<9>(u128::from(price).strict_mul(u128::from(total_alpha)))
}

/// Returns the change from the `old` price to the `cur` price as the ratio `(cur − old) / old`,
/// so a fall to a third is `-0.6666666666666666`. `None` when there is no `old` price or it is 0.
///
/// The subtraction runs on the integers, and one `f64` division follows. While both prices are
/// below 2^53 rao per alpha, which is 9,007,199 TAO per alpha, both operands convert to `f64`
/// exactly, so the result is the `f64` nearest the exact ratio. Above that each operand rounds
/// once as well, and the relative error stays below 2^-51.
pub fn price_change_1d(cur: u64, old: Option<u64>) -> Option<f64> {
    let old = old.filter(|&old| old != 0)?;
    let magnitude = cur.abs_diff(old) as f64 / old as f64;

    Some(if cur < old { -magnitude } else { magnitude })
}

/// A lifetime volume that is below its value a day before. The chain only adds to the counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the lifetime volume went down from {old} to {cur}")]
pub struct VolumeWentDown {
    /// The lifetime volume now.
    pub cur: u128,
    /// The lifetime volume a day before.
    pub old: u128,
}

/// Returns the volume traded since the `old` lifetime volume. `None` when there is no `old`
/// volume.
pub fn volume_1d(cur: u128, old: Option<u128>) -> Result<Option<u128>, VolumeWentDown> {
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
    fn zero_is_0() {
        assert_eq!(rao_to_tao(0), "0");
        assert_eq!(market_cap(0, 5), "0");
        assert_eq!(fmt_scaled::<16>(0), "0");
    }

    #[test]
    fn whole_price_has_no_decimal_point() {
        assert_eq!(rao_to_tao(1_000_000_000), "1");
        assert_eq!(market_cap(2_000_000_000, 3_000_000_000), "6000000000");
    }

    #[test]
    fn fraction_drops_trailing_zeros() {
        assert_eq!(rao_to_tao(1_500_000_000), "1.5");
        assert_eq!(rao_to_tao(100), "0.0000001");
        assert_eq!(market_cap(1_234_567_891, 1_000), "1234.567891");
    }

    #[test]
    fn nine_fraction_digits_keep_leading_zeros() {
        assert_eq!(rao_to_tao(1), "0.000000001");
        assert_eq!(rao_to_tao(123_456_789_012), "123.456789012");
        assert_eq!(market_cap(3, 7), "0.000000021");
    }

    #[test]
    fn price_change_of_a_rise_is_a_positive_ratio() {
        assert_eq!(price_change_1d(6, Some(3)), Some(1.0));
        assert_eq!(price_change_1d(1_001, Some(1_000)), Some(0.001));
        assert_eq!(price_change_1d(4, Some(3)), Some(1.0 / 3.0));
        assert_eq!(price_change_1d(u64::MAX, Some(1)), Some(u64::MAX as f64));
    }

    #[test]
    fn price_change_of_a_fall_is_a_negative_ratio() {
        assert_eq!(price_change_1d(1, Some(3)), Some(-0.666_666_666_666_666_6));
        assert_eq!(price_change_1d(999, Some(1_000)), Some(-0.001));
        assert_eq!(price_change_1d(0, Some(u64::MAX)), Some(-1.0));
    }

    #[test]
    fn price_change_of_an_equal_price_is_0_with_no_sign() {
        let flat = price_change_1d(3, Some(3)).unwrap();

        assert_eq!(flat, 0.0);
        assert!(flat.is_sign_positive());
    }

    #[test]
    fn price_change_is_none_without_an_old_price_and_for_an_old_price_of_0() {
        assert_eq!(price_change_1d(5, None), None);
        assert_eq!(price_change_1d(5, Some(0)), None);
        assert_eq!(price_change_1d(0, Some(0)), None);
    }

    /// `cur / old − 1` in `f64` gives 1.000000082740371e-9 for the first case.
    #[test]
    fn price_change_subtracts_the_integers_before_it_divides() {
        assert_eq!(
            price_change_1d(1_000_000_001, Some(1_000_000_000)),
            Some(1e-9)
        );
        assert_eq!(
            price_change_1d((1 << 53) - 1, Some(1)),
            Some(9_007_199_254_740_990.0)
        );
    }

    #[test]
    fn volume_is_the_rise_of_the_lifetime_volume() {
        assert_eq!(volume_1d(10, Some(4)), Ok(Some(6)));
        assert_eq!(volume_1d(10, Some(0)), Ok(Some(10)));
        assert_eq!(volume_1d(7, Some(7)), Ok(Some(0)));
        assert_eq!(volume_1d(u128::MAX, Some(0)), Ok(Some(u128::MAX)));
    }

    #[test]
    fn volume_is_none_without_an_old_row() {
        assert_eq!(volume_1d(10, None), Ok(None));
    }

    #[test]
    fn volume_is_an_error_that_names_both_values_when_the_counter_went_down() {
        let went_down = volume_1d(4, Some(10)).unwrap_err();

        assert_eq!(went_down, VolumeWentDown { cur: 4, old: 10 });
        assert_eq!(
            went_down.to_string(),
            "the lifetime volume went down from 10 to 4"
        );
    }

    #[test]
    fn format_matches_the_squid_cases() {
        assert_eq!(rao_to_tao(u64::MAX), "18446744073.709551615");
        assert_eq!(
            market_cap(u64::MAX, u64::MAX),
            "340282366920938463426481119284.349108225"
        );
    }

    #[test]
    fn fmt_scaled_spans_every_scale() {
        assert_eq!(fmt_scaled::<0>(42), "42");
        assert_eq!(
            fmt_scaled::<38>(u128::MAX),
            "3.40282366920938463463374607431768211455"
        );
    }

    proptest! {
        #[test]
        fn format_never_panics_on_any_u64(a in any::<u64>(), b in any::<u64>()) {
            let tao = rao_to_tao(a);
            let (whole, frac) = tao.split_once('.').unwrap_or((&tao, ""));
            prop_assert_eq!(format!("{whole}{frac:0<9}").parse::<u64>(), Ok(a));

            prop_assert_eq!(market_cap(a, b), market_cap(b, a));

            let change = price_change_1d(a, Some(b));
            prop_assert_eq!(change.is_some(), b != 0);
            prop_assert_eq!(change.is_some_and(|change| change < 0.0), a < b && b != 0);
            prop_assert_eq!(change == Some(0.0), a == b && b != 0);
            prop_assert_eq!(price_change_1d(a, None), None);

            let volume = volume_1d(u128::from(a), Some(u128::from(b)));
            prop_assert_eq!(volume.is_err(), a < b);
            prop_assert_eq!(volume.ok().flatten(), a.checked_sub(b).map(u128::from));
        }
    }
}

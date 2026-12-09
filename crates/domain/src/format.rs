//! The number strings of `GET /pools`, printed the way the squid prints them.

use std::num::{NonZeroU64, NonZeroU128};

const RATIO_SCALE: u128 = 1_000_000_000_000_000_000;

/// Prints `value / 10^SCALE` with at most `SCALE` fraction digits, trailing zeros removed.
///
/// A whole value has no decimal point, and zero is `"0"`. A `SCALE` above 38 fails the build.
pub fn fmt_scaled<const SCALE: u32>(value: u128) -> String {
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

/// Prints the percent change from the `old` price to the `cur` price.
///
/// The change truncates toward zero at 16 fraction digits, and a fall has a `-` prefix. It is
/// `"0"` when there is no `old` price or it is 0.
pub fn price_change_1_day(cur: u64, old: Option<u64>) -> String {
    let Some(old) = old.and_then(NonZeroU64::new) else {
        return "0".to_owned();
    };
    // The squid prints `scaled × 100` with 18 digits, which is `scaled` with 16.
    let scaled =
        u128::from(cur.abs_diff(old.get())).strict_mul(RATIO_SCALE) / NonZeroU128::from(old);
    let magnitude = fmt_scaled::<16>(scaled);
    if cur < old.get() && scaled != 0 {
        format!("-{magnitude}")
    } else {
        magnitude
    }
}

/// Returns the volume traded since the `old` lifetime volume.
///
/// It is 0 when there is no `old` volume or the counter went down.
pub fn tao_volume_24_hr(cur: u128, old: Option<u128>) -> u128 {
    old.and_then(|old| cur.checked_sub(old)).unwrap_or(0)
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
        assert_eq!(price_change_1_day(6, Some(3)), "100");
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
    fn price_change_truncates_toward_zero() {
        assert_eq!(price_change_1_day(1, Some(3)), "-66.6666666666666666");
        assert_eq!(
            price_change_1_day(2_000_000_000_000_000_000, Some(2_000_000_000_000_000_001)),
            "0"
        );
        assert_eq!(
            price_change_1_day(2_000_000_000_000_000_001, Some(2_000_000_000_000_000_000)),
            "0"
        );
    }

    #[test]
    fn price_change_caps_at_16_digits() {
        assert_eq!(price_change_1_day(4, Some(3)), "33.3333333333333333");
        assert_eq!(price_change_1_day(1, Some(7)), "-85.7142857142857142");
    }

    #[test]
    fn negative_change_has_minus() {
        assert_eq!(price_change_1_day(999, Some(1_000)), "-0.1");
        assert_eq!(price_change_1_day(0, Some(u64::MAX)), "-100");
    }

    #[test]
    fn price_change_without_an_old_price_is_0() {
        assert_eq!(price_change_1_day(5, None), "0");
        assert_eq!(price_change_1_day(5, Some(0)), "0");
        assert_eq!(price_change_1_day(3, Some(3)), "0");
    }

    #[test]
    fn volume_is_0_without_an_old_row_or_when_it_went_down() {
        assert_eq!(tao_volume_24_hr(10, Some(4)), 6);
        assert_eq!(tao_volume_24_hr(10, Some(0)), 10);
        assert_eq!(tao_volume_24_hr(7, Some(7)), 0);
        assert_eq!(tao_volume_24_hr(4, Some(10)), 0);
        assert_eq!(tao_volume_24_hr(10, None), 0);
    }

    #[test]
    fn format_matches_the_squid_cases() {
        assert_eq!(rao_to_tao(u64::MAX), "18446744073.709551615");
        assert_eq!(
            market_cap(u64::MAX, u64::MAX),
            "340282366920938463426481119284.349108225"
        );
        assert_eq!(price_change_1_day(3, Some(1)), "200");
        assert_eq!(price_change_1_day(1_001, Some(1_000)), "0.1");
        assert_eq!(
            price_change_1_day(u64::MAX, Some(1)),
            "1844674407370955161400"
        );
        assert_eq!(tao_volume_24_hr(u128::MAX, Some(0)), u128::MAX);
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

            let change = price_change_1_day(a, Some(b));
            prop_assert_eq!(change.starts_with('-'), a < b && change != "0");
            prop_assert_eq!(price_change_1_day(a, None), "0");

            let volume = tao_volume_24_hr(u128::from(a), Some(u128::from(b)));
            prop_assert_eq!(volume, u128::from(a.saturating_sub(b)));
        }
    }
}

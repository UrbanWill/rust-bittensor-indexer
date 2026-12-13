//! The one place where an integer becomes an `f64`.
//!
//! The workspace denies `as` casts, because a cast that truncates, wraps or loses its sign
//! compiles without a word. An `f64` has no `From` for an integer wider than 32 bits, so each
//! conversion here rounds, and says so.

/// Converts an integer to the nearest `f64`.
///
/// Every integer up to 2^53 in magnitude converts exactly. A larger one rounds to the nearest
/// `f64`, an error below one part in 2^53, which a ratio, a rate, or a metric does not notice.
/// The conversion never fails and never wraps.
pub trait ToF64 {
    /// The nearest `f64`.
    fn to_f64(self) -> f64;
}

impl ToF64 for u64 {
    #[expect(
        clippy::as_conversions,
        reason = "a u64 rounds to the nearest f64, as documented"
    )]
    fn to_f64(self) -> f64 {
        self as f64
    }
}

impl ToF64 for i64 {
    #[expect(
        clippy::as_conversions,
        reason = "an i64 rounds to the nearest f64, as documented"
    )]
    fn to_f64(self) -> f64 {
        self as f64
    }
}

impl ToF64 for i128 {
    #[expect(
        clippy::as_conversions,
        reason = "an i128 rounds to the nearest f64, as documented"
    )]
    fn to_f64(self) -> f64 {
        self as f64
    }
}

impl ToF64 for usize {
    fn to_f64(self) -> f64 {
        u64::try_from(self).unwrap_or(u64::MAX).to_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_integer_up_to_2_pow_53_converts_exactly() {
        assert_eq!(0_u64.to_f64(), 0.0);
        assert_eq!((1_u64 << 53).to_f64(), 9_007_199_254_740_992.0);
        assert_eq!(((1_u64 << 53) - 1).to_f64(), 9_007_199_254_740_991.0);
        assert_eq!((-(1_i64 << 53)).to_f64(), -9_007_199_254_740_992.0);
        assert_eq!(7_usize.to_f64(), 7.0);
        assert_eq!((-3_i128).to_f64(), -3.0);
    }

    #[test]
    fn a_larger_integer_rounds_to_the_nearest_f64() {
        assert_eq!(((1_u64 << 53) + 1).to_f64(), 9_007_199_254_740_992.0);
        assert_eq!(u64::MAX.to_f64(), 18_446_744_073_709_551_616.0);
        assert_eq!(i64::MIN.to_f64(), -9_223_372_036_854_775_808.0);
        assert_eq!(
            i128::MAX.to_f64(),
            170_141_183_460_469_231_731_687_303_715_884_105_728.0
        );
    }
}

//! Amounts in a response body.

use serde::{Serialize, Serializer};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};

/// An integer amount that serializes as a JSON string, such as `"1000"`. tao-data-api's schemas
/// want a string, and a JSON number loses precision above 2^53 in JavaScript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AmountString(pub u128);

impl From<u64> for AmountString {
    fn from(v: u64) -> Self {
        AmountString(u128::from(v))
    }
}

impl Serialize for AmountString {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&self.0)
    }
}

impl utoipa::PartialSchema for AmountString {
    /// A string of decimal digits, which a derive cannot see through the hand-written `Serialize`.
    fn schema() -> RefOr<Schema> {
        ObjectBuilder::new()
            .schema_type(Type::String)
            .pattern(Some("^[0-9]+$"))
            .description(Some("An integer amount as a string of decimal digits"))
            .into()
    }
}

impl utoipa::ToSchema for AmountString {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_amount_serializes_as_a_string_at_any_size() {
        let json = |amount: AmountString| serde_json::to_string(&amount).unwrap();

        assert_eq!(json(1_000_u64.into()), r#""1000""#);
        assert_eq!(json(u64::MAX.into()), r#""18446744073709551615""#);
        assert_eq!(
            json(AmountString(18_446_744_073_709_551_620)),
            r#""18446744073709551620""#
        );
        assert_eq!(
            json(AmountString(u128::MAX)),
            r#""340282366920938463463374607431768211455""#
        );
    }
}

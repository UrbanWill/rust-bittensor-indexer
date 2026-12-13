//! Amounts in a response body.

use bt_domain::{Alpha, Rao, RaoSum};
use serde::{Serialize, Serializer};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};

/// An integer amount that serializes as a JSON string, such as `"1000"`. A JSON number loses
/// precision above 2^53 in JavaScript. It is made only from a typed amount, and the name of the
/// field that holds it ends in that amount's unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AmountString(u128);

impl From<Rao> for AmountString {
    fn from(rao: Rao) -> Self {
        AmountString(u128::from(rao.get()))
    }
}

impl From<RaoSum> for AmountString {
    fn from(rao: RaoSum) -> Self {
        AmountString(rao.get())
    }
}

impl From<Alpha> for AmountString {
    fn from(alpha: Alpha) -> Self {
        AmountString(u128::from(alpha.get()))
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

        assert_eq!(json(Rao::new(1_000).into()), r#""1000""#);
        assert_eq!(json(Alpha::new(1_000).into()), r#""1000""#);
        assert_eq!(json(Rao::new(u64::MAX).into()), r#""18446744073709551615""#);
        assert_eq!(
            json(RaoSum::new(18_446_744_073_709_551_620).into()),
            r#""18446744073709551620""#
        );
        assert_eq!(
            json(RaoSum::new(u128::MAX).into()),
            r#""340282366920938463463374607431768211455""#
        );
    }
}

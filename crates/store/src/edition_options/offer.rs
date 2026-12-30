//! Source rules for browse-only AppDetails package quotes.
//!
//! The App price overview can establish the regional denomination, never
//! the package's original amount or promo. The StoreBrowse PurchaseOption
//! schema has those values but no currency, and it is not this response.
//! Do not join by matching amounts/captions or take the first package.

use super::EditionPrice;
use crate::RawSub;
use serde_json::Value;

fn valid_currency(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_alphabetic())
}

pub(super) fn from_app_details_row(row: &RawSub, regional_currency: &str) -> Option<EditionPrice> {
    if !valid_currency(regional_currency)
        || (!row.currency.is_null()
            && !row
                .currency
                .as_str()
                .is_some_and(|code| code.trim().eq_ignore_ascii_case(regional_currency)))
    {
        return None;
    }
    Some(EditionPrice {
        final_in_minor_units: explicit_minor_units(&row.price_in_cents_with_discount)?,
        currency: regional_currency.to_owned(),
    })
}

fn explicit_minor_units(value: &Value) -> Option<u64> {
    let amount = value.as_u64().or_else(|| {
        let digits = value.as_str()?.trim();
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    })?;
    // Provider amounts are in the nonnegative signed 64-bit range.
    i64::try_from(amount).ok().map(|_| amount)
}

impl EditionPrice {
    /// This is only the package's disclosed final amount. Even a matching
    /// denomination is not purchase, availability, or discount evidence.
    pub fn amount_for_currency(&self, currency: &str) -> Option<u64> {
        (valid_currency(currency)
            && self.currency.eq_ignore_ascii_case(currency)
            && i64::try_from(self.final_in_minor_units).is_ok())
        .then_some(self.final_in_minor_units)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn m24t_pkg_amount_requires_integer_minor_units_in_provider_range() {
        for (input, expected) in [
            (json!(0), Some(0)),
            (json!(" 0009 "), Some(9)),
            (json!(9223372036854775807_u64), Some(9223372036854775807)),
            (json!(9223372036854775808_u64), None),
            (json!("18446744073709551616"), None),
            (json!("+900"), None),
            (json!("+0"), None),
            (json!("-1"), None),
            (json!(9.0), None),
            (json!("9.00"), None),
            (json!("\u{ff19}"), None),
            (json!(true), None),
            (Value::Null, None),
        ] {
            assert_eq!(explicit_minor_units(&input), expected, "{input}");
        }
    }

    #[test]
    fn m24t_edition_amount_does_not_cross_currency_at_render_boundary() {
        let price = EditionPrice {
            final_in_minor_units: 1201,
            currency: "USD".into(),
        };
        assert_eq!(price.amount_for_currency("usd"), Some(1201));
        for currency in ["EUR", "", "US", "US ", "USDD", "USD "] {
            assert_eq!(price.amount_for_currency(currency), None, "{currency}");
        }
        let overflow = EditionPrice {
            final_in_minor_units: u64::MAX,
            ..price
        };
        assert_eq!(overflow.amount_for_currency("USD"), None);
    }
}

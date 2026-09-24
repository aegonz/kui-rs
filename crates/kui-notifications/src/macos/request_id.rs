//! Encode/decode `ToastId`s into `UNNotificationRequest` identifiers.
//!
//! `UNUserNotificationCenter` round-trips the request identifier (a string)
//! back to the delegate when the user interacts with the notification. We
//! encode our `ToastId` into the identifier so the delegate can recover it
//! without a side-channel lookup.

use crate::id::ToastId;

/// Prefix every kui-emitted notification identifier carries. Lets us filter
/// out unrelated notifications other modules might post.
pub const REQUEST_ID_PREFIX: &str = "kui-toast-";

/// Encode a `ToastId` into a `UNNotificationRequest` identifier.
#[must_use]
pub fn format(id: ToastId) -> String {
    format!("{REQUEST_ID_PREFIX}{}", id.as_u64())
}

/// Decode a `UNNotificationRequest` identifier back into a `ToastId`.
///
/// Returns `None` if the identifier was not produced by [`format`] or the
/// numeric portion failed to parse.
#[must_use]
pub fn parse(identifier: &str) -> Option<ToastId> {
    let raw = identifier.strip_prefix(REQUEST_ID_PREFIX)?;
    raw.parse::<u64>().ok().map(ToastId::from_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_format_parse() {
        let id = ToastId::from_raw(12345);
        let encoded = format(id);
        assert_eq!(encoded, "kui-toast-12345");
        assert_eq!(parse(&encoded), Some(id));
    }

    #[test]
    fn parse_rejects_unknown_prefix() {
        assert!(parse("foreign-notification-1").is_none());
    }

    #[test]
    fn parse_rejects_empty_suffix() {
        assert!(parse(REQUEST_ID_PREFIX).is_none());
    }

    #[test]
    fn parse_rejects_non_numeric_suffix() {
        assert!(parse("kui-toast-abc").is_none());
    }

    #[test]
    fn parse_accepts_zero() {
        assert_eq!(parse("kui-toast-0"), Some(ToastId::from_raw(0)));
    }

    #[test]
    fn format_roundtrips_extreme_value() {
        let id = ToastId::from_raw(u64::MAX);
        assert_eq!(parse(&format(id)), Some(id));
    }
}

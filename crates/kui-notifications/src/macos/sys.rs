//! Hand-written objc2 bindings for `UserNotifications.framework`.
//!
//! **Status (Phase A):** the architecture, registry, delegate routing, and
//! request-id codec around this module are implemented and tested. The FFI
//! itself is intentionally left as a focused follow-up: writing the
//! `extern_class!` / `extern_methods!` / `declare_class!` macros for
//! `UNUserNotificationCenter` and friends is best done offline against the
//! real Apple headers (the macro form drifts between objc2 minor versions
//! and across the 0.5 / 0.6 transition). The next implementation pass should
//! fill in this module against a known-good objc2 version pinned in
//! `Cargo.toml`, or swap to a maintained crate (`objc2-user-notifications`)
//! if/when one ships.
//!
//! All the pure-Rust pieces the backend depends on
//! ([`super::categories`], [`super::delegate`], [`super::request_id`],
//! [`super::bundle`]) are exercised by unit tests and are FFI-independent —
//! the only thing missing is the boundary between this module and Cocoa.
//!
//! `#[allow(unsafe_code)]` is scoped to this module for that future work.

#![allow(dead_code)]

use crate::backend::BackendEvent;

/// Sender type the (future) delegate forwards events into.
pub type DelegateSender = Box<dyn Fn(BackendEvent) + Send + Sync>;

/// Mirror of Apple's `UNAuthorizationStatus`. Used by tests and the future
/// FFI layer alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationStatus {
    NotDetermined,
    Denied,
    Authorized,
    Provisional,
    Ephemeral,
    Unknown(i64),
}

impl AuthorizationStatus {
    /// Map Apple's raw integer to the enum.
    #[must_use]
    pub fn from_raw(raw: i64) -> Self {
        match raw {
            0 => Self::NotDetermined,
            1 => Self::Denied,
            2 => Self::Authorized,
            3 => Self::Provisional,
            4 => Self::Ephemeral,
            other => Self::Unknown(other),
        }
    }
}

/// `UNAuthorizationOptions` bitfield.
#[derive(Debug, Clone, Copy)]
pub struct AuthorizationOptions {
    pub bits: u64,
}

impl AuthorizationOptions {
    pub const BADGE: Self = Self { bits: 1 << 0 };
    pub const SOUND: Self = Self { bits: 1 << 1 };
    pub const ALERT: Self = Self { bits: 1 << 2 };
    pub const PROVISIONAL: Self = Self { bits: 1 << 6 };

    #[must_use]
    pub const fn standard() -> Self {
        Self {
            bits: Self::BADGE.bits | Self::SOUND.bits | Self::ALERT.bits,
        }
    }
}

/// `UNNotificationActionOptions` bitfield.
#[derive(Debug, Clone, Copy, Default)]
pub struct ActionOptions {
    pub bits: u64,
}

impl ActionOptions {
    pub const AUTH_REQUIRED: Self = Self { bits: 1 << 0 };
    pub const DESTRUCTIVE: Self = Self { bits: 1 << 1 };
    pub const FOREGROUND: Self = Self { bits: 1 << 2 };

    /// Standard "tap to bring app forward" options.
    #[must_use]
    pub const fn standard() -> Self {
        Self::FOREGROUND
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_status_known_values() {
        assert_eq!(
            AuthorizationStatus::from_raw(0),
            AuthorizationStatus::NotDetermined,
        );
        assert_eq!(
            AuthorizationStatus::from_raw(1),
            AuthorizationStatus::Denied,
        );
        assert_eq!(
            AuthorizationStatus::from_raw(2),
            AuthorizationStatus::Authorized,
        );
        assert_eq!(
            AuthorizationStatus::from_raw(3),
            AuthorizationStatus::Provisional,
        );
        assert_eq!(
            AuthorizationStatus::from_raw(4),
            AuthorizationStatus::Ephemeral,
        );
    }

    #[test]
    fn authorization_status_unknown_preserves_raw() {
        assert_eq!(
            AuthorizationStatus::from_raw(99),
            AuthorizationStatus::Unknown(99),
        );
    }

    #[test]
    fn authorization_options_standard_combines_three_flags() {
        let bits = AuthorizationOptions::standard().bits;
        assert!(bits & AuthorizationOptions::BADGE.bits != 0);
        assert!(bits & AuthorizationOptions::SOUND.bits != 0);
        assert!(bits & AuthorizationOptions::ALERT.bits != 0);
        assert!(bits & AuthorizationOptions::PROVISIONAL.bits == 0);
    }

    #[test]
    fn action_options_default_is_zero() {
        assert_eq!(ActionOptions::default().bits, 0);
    }

    #[test]
    fn action_options_standard_is_foreground() {
        assert_eq!(
            ActionOptions::standard().bits,
            ActionOptions::FOREGROUND.bits
        );
    }
}

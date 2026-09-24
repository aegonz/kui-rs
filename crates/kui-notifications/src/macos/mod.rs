//! macOS UserNotifications backend.
//!
//! Routes toasts to the system Notification Center via the
//! `UNUserNotificationCenter` API. Most of this module is pure Rust —
//! request-id encoding, action category bookkeeping, delegate routing — so
//! it is exercisable from cross-platform unit tests. The thin objc2 binding
//! layer in [`sys`] is the only place `unsafe` is permitted.

pub mod backend;
pub mod bundle;
pub mod categories;
pub mod delegate;
pub mod request_id;

#[allow(unsafe_code)]
pub mod sys;

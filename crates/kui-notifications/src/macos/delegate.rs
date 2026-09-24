//! `UNUserNotificationCenterDelegate` wiring.
//!
//! The objc2 subclass that implements the delegate selectors lives in
//! [`sys`](super::sys); this module owns the **pure** Rust logic that maps
//! delegate inputs (action identifier + request identifier) to a
//! [`BackendEvent`]. Keeping the routing pure means it is fully unit-tested
//! without an objc runtime.

use crate::backend::BackendEvent;
use crate::id::ToastId;
use crate::macos::request_id;
use crate::toast::{ActionId, DismissReason};

/// Apple's reserved action identifier for "user tapped the notification
/// itself" (no specific button). Mirrors `UNNotificationDefaultActionIdentifier`.
pub const DEFAULT_ACTION_IDENTIFIER: &str = "com.apple.UNNotificationDefaultActionIdentifier";

/// Apple's reserved action identifier for "user dismissed without action".
/// Mirrors `UNNotificationDismissActionIdentifier`.
pub const DISMISS_ACTION_IDENTIFIER: &str = "com.apple.UNNotificationDismissActionIdentifier";

/// Compute the [`BackendEvent`] for a delegate response.
///
/// `request_id_str` is `response.notification.request.identifier`.
/// `action_id_str` is `response.actionIdentifier`.
///
/// Returns `None` when the request identifier doesn't belong to us — the
/// caller should silently ignore those (they are notifications other modules
/// may have posted under the same delegate).
#[must_use]
pub fn route_response(action_id_str: &str, request_id_str: &str) -> Option<BackendEvent> {
    let toast_id = request_id::parse(request_id_str)?;
    let reason = classify_action(action_id_str);
    Some(BackendEvent::Dismissed(toast_id, reason))
}

fn classify_action(action_id_str: &str) -> DismissReason {
    match action_id_str {
        DEFAULT_ACTION_IDENTIFIER => DismissReason::UserAction,
        DISMISS_ACTION_IDENTIFIER => DismissReason::UserAction,
        custom => DismissReason::ActionTriggered(ActionId::from_string(custom.to_owned())),
    }
}

/// Synthesise the [`BackendEvent`] for `willPresent` (notification is about
/// to render). We surface this as `Presented` so the center can promote
/// state.
#[must_use]
pub fn route_will_present(request_id_str: &str) -> Option<BackendEvent> {
    let toast_id = request_id::parse(request_id_str)?;
    Some(BackendEvent::Presented(toast_id))
}

/// Synthesise the [`BackendEvent`] when the OS reports a notification was
/// removed without user interaction (e.g. `removeDeliveredNotifications`
/// from elsewhere). Reuse for `SystemReplaced` semantics.
#[must_use]
pub fn route_system_replaced(request_id_str: &str) -> Option<BackendEvent> {
    let toast_id = request_id::parse(request_id_str)?;
    Some(BackendEvent::Dismissed(
        toast_id,
        DismissReason::SystemReplaced,
    ))
}

/// Build the request identifier for a toast id (re-export).
#[must_use]
pub fn request_id_for(id: ToastId) -> String {
    request_id::format(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::ToastId;

    #[test]
    fn default_action_maps_to_user_action() {
        let event = route_response(
            DEFAULT_ACTION_IDENTIFIER,
            &request_id_for(ToastId::from_raw(7)),
        );
        assert!(matches!(
            event,
            Some(BackendEvent::Dismissed(id, DismissReason::UserAction)) if id == ToastId::from_raw(7),
        ));
    }

    #[test]
    fn dismiss_action_maps_to_user_action() {
        let event = route_response(
            DISMISS_ACTION_IDENTIFIER,
            &request_id_for(ToastId::from_raw(9)),
        );
        assert!(matches!(
            event,
            Some(BackendEvent::Dismissed(_, DismissReason::UserAction)),
        ));
    }

    #[test]
    fn custom_action_maps_to_action_triggered() {
        let event = route_response("undo", &request_id_for(ToastId::from_raw(3)));
        match event {
            Some(BackendEvent::Dismissed(id, DismissReason::ActionTriggered(action))) => {
                assert_eq!(id, ToastId::from_raw(3));
                assert_eq!(action.as_str(), "undo");
            }
            other => panic!("expected ActionTriggered, got {other:?}"),
        }
    }

    #[test]
    fn foreign_request_id_returns_none() {
        let event = route_response("undo", "some-foreign-notification");
        assert!(event.is_none());
    }

    #[test]
    fn will_present_maps_to_presented() {
        let event = route_will_present(&request_id_for(ToastId::from_raw(11)));
        assert!(matches!(
            event,
            Some(BackendEvent::Presented(id)) if id == ToastId::from_raw(11),
        ));
    }

    #[test]
    fn will_present_foreign_returns_none() {
        assert!(route_will_present("foreign").is_none());
    }

    #[test]
    fn system_replaced_routing() {
        let event = route_system_replaced(&request_id_for(ToastId::from_raw(5)));
        assert!(matches!(
            event,
            Some(BackendEvent::Dismissed(id, DismissReason::SystemReplaced)) if id == ToastId::from_raw(5),
        ));
    }

    #[test]
    fn system_replaced_foreign_returns_none() {
        assert!(route_system_replaced("foreign").is_none());
    }
}

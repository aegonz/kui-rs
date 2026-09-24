//! User-facing toast data: builder, severity, actions, dismissal reasons.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use crate::id::ToastId;
use crate::permission::PermissionStatus;

/// Maximum number of actions a toast may carry.
///
/// Matches macOS `UNNotificationCategory`'s practical upper bound.
/// Excess actions added through [`Toast::action`] are silently dropped to keep
/// the builder infallible (the dropped count is logged at `tracing::warn`).
pub const MAX_TOAST_ACTIONS: usize = 4;

/// Where an in-app toast should be rendered.
///
/// OS backends ignore this; it is a hint for the in-app renderer only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastPosition {
    /// Top-left corner of the host window.
    TopLeft,
    /// Top-center of the host window.
    TopCenter,
    /// Top-right corner of the host window.
    TopRight,
    /// Bottom-left corner of the host window.
    BottomLeft,
    /// Bottom-center of the host window. Default.
    #[default]
    BottomCenter,
    /// Bottom-right corner of the host window.
    BottomRight,
}

/// Severity / category for a toast.
///
/// OS backends translate this to the closest available system styling.
/// In-app rendering reads severity-keyed colors from the theme.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ToastSeverity {
    /// General information (default).
    #[default]
    Info,
    /// A successful action completed.
    Success,
    /// Something needs attention but is not failing.
    Warning,
    /// Something failed.
    Error,
    /// Custom severity. Apps can extend the palette without touching the enum.
    Custom(SeverityKey),
}

/// Stable key for app-defined severities.
///
/// Strings are `&'static` so the key is `Copy + Hash + Eq` and can be used as
/// a map key without allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SeverityKey(pub &'static str);

/// How long a toast should remain visible before auto-dismissing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastDuration {
    /// Backend chooses: OS uses the system default; in-app uses 4 seconds.
    #[default]
    Default,
    /// Auto-dismiss after the given duration.
    Fixed(Duration),
    /// Never auto-dismiss. The toast stays until the user (or
    /// [`ToastCenter::dismiss`](crate::ToastCenter::dismiss)) clears it.
    Persistent,
}

/// SF-Symbol-style icon name.
///
/// On macOS this maps to `UNNotificationAttachment` lookups; on other
/// backends it is a free-form key the in-app renderer may translate to a
/// glyph or SVG asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolName(pub Cow<'static, str>);

impl SymbolName {
    /// Build from a `&'static str`.
    #[must_use]
    pub const fn from_static(name: &'static str) -> Self {
        Self(Cow::Borrowed(name))
    }
}

/// Icon to render alongside the toast.
#[derive(Debug, Clone, PartialEq)]
pub enum ToastIcon {
    /// Named glyph (SF Symbol on macOS, internal icon set elsewhere).
    Symbol(SymbolName),
    /// Raw image bytes. PNG recommended.
    Image(Arc<[u8]>),
    /// Backend chooses based on severity.
    Default,
}

/// Stable identifier for a toast action.
///
/// Round-trips through OS notification identifiers so action callbacks can
/// match the `ActionId` they were registered with.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActionId(pub Cow<'static, str>);

impl ActionId {
    /// Build from a `&'static str` without allocating.
    #[must_use]
    pub const fn from_static(id: &'static str) -> Self {
        Self(Cow::Borrowed(id))
    }

    /// Build from an owned [`String`].
    #[must_use]
    pub fn from_string(id: String) -> Self {
        Self(Cow::Owned(id))
    }

    /// Borrow the inner str.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ActionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A user-tappable action attached to a toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastAction {
    /// Caller-defined id surfaced in the dismiss callback.
    pub id: ActionId,
    /// Localised button label.
    pub title: String,
    /// macOS: `UNNotificationActionOptions::destructive` (red text).
    pub destructive: bool,
    /// macOS: `UNNotificationActionOptions::authenticationRequired`.
    pub authentication_required: bool,
}

impl ToastAction {
    /// Build a primary, non-destructive action.
    #[must_use]
    pub fn primary(id: ActionId, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            destructive: false,
            authentication_required: false,
        }
    }

    /// Build a destructive action.
    #[must_use]
    pub fn destructive(id: ActionId, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            destructive: true,
            authentication_required: false,
        }
    }

    /// Mark this action as requiring re-authentication before firing.
    #[must_use]
    pub fn require_auth(mut self) -> Self {
        self.authentication_required = true;
        self
    }
}

/// Why a toast was dismissed.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DismissReason {
    /// Auto-dismiss timer fired.
    Timeout,
    /// User explicitly closed the toast (X / swipe / system action UI).
    UserAction,
    /// User tapped one of the toast's [`ToastAction`]s.
    ActionTriggered(ActionId),
    /// `ToastCenter::dismiss` or `dismiss_all` removed it.
    Programmatic,
    /// A new toast with the same `group_id` replaced this one.
    Replaced {
        /// Id of the replacing toast.
        by: ToastId,
    },
    /// OS Notification Center collapsed or replaced the toast outside our
    /// control.
    SystemReplaced,
    /// Backend died or could never deliver the toast.
    BackendUnavailable,
}

/// Lifecycle event broadcast by [`ToastCenter::events`](crate::ToastCenter::events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastEvent {
    /// Backend confirmed the toast is visible.
    Presented {
        /// Toast id.
        id: ToastId,
    },
    /// Toast is no longer visible.
    Dismissed {
        /// Toast id.
        id: ToastId,
        /// Why the toast was dismissed.
        reason: DismissReason,
    },
    /// Permission state for the active backend changed.
    PermissionChanged(PermissionStatus),
}

type DismissCallback = Arc<dyn Fn(DismissReason) + Send + Sync + 'static>;

/// Builder for a single toast notification.
///
/// All fields are optional except `title` (set in [`Toast::new`]). Builder
/// methods consume `self` and return it, so calls chain.
#[derive(Clone)]
pub struct Toast {
    pub(crate) title: String,
    pub(crate) body: Option<String>,
    pub(crate) icon: Option<ToastIcon>,
    pub(crate) severity: ToastSeverity,
    pub(crate) duration: ToastDuration,
    pub(crate) position_hint: Option<ToastPosition>,
    pub(crate) actions: Vec<ToastAction>,
    pub(crate) on_dismiss: Option<DismissCallback>,
    pub(crate) group_id: Option<String>,
}

impl std::fmt::Debug for Toast {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Toast")
            .field("title", &self.title)
            .field("body", &self.body)
            .field("icon", &self.icon)
            .field("severity", &self.severity)
            .field("duration", &self.duration)
            .field("position_hint", &self.position_hint)
            .field("actions", &self.actions)
            .field("group_id", &self.group_id)
            .field("has_on_dismiss", &self.on_dismiss.is_some())
            .finish()
    }
}

impl Toast {
    /// Build a toast with the given title and default severity ([`ToastSeverity::Info`]).
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: None,
            icon: None,
            severity: ToastSeverity::Info,
            duration: ToastDuration::Default,
            position_hint: None,
            actions: Vec::new(),
            on_dismiss: None,
            group_id: None,
        }
    }

    /// Shortcut for `Toast::new(title).severity(Info)`.
    #[must_use]
    pub fn info(title: impl Into<String>) -> Self {
        Self::new(title).severity(ToastSeverity::Info)
    }

    /// Shortcut for `Toast::new(title).severity(Success)`.
    #[must_use]
    pub fn success(title: impl Into<String>) -> Self {
        Self::new(title).severity(ToastSeverity::Success)
    }

    /// Shortcut for `Toast::new(title).severity(Warning)`.
    #[must_use]
    pub fn warning(title: impl Into<String>) -> Self {
        Self::new(title).severity(ToastSeverity::Warning)
    }

    /// Shortcut for `Toast::new(title).severity(Error)`.
    #[must_use]
    pub fn error(title: impl Into<String>) -> Self {
        Self::new(title).severity(ToastSeverity::Error)
    }

    /// Set the toast body.
    #[must_use]
    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Set the toast icon.
    #[must_use]
    pub fn icon(mut self, icon: ToastIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Set the severity.
    #[must_use]
    pub fn severity(mut self, severity: ToastSeverity) -> Self {
        self.severity = severity;
        self
    }

    /// Set a fixed auto-dismiss duration.
    #[must_use]
    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = ToastDuration::Fixed(duration);
        self
    }

    /// Mark the toast as persistent (no auto-dismiss).
    #[must_use]
    pub fn persistent(mut self) -> Self {
        self.duration = ToastDuration::Persistent;
        self
    }

    /// Hint where the in-app renderer should place this toast.
    #[must_use]
    pub fn position_hint(mut self, position: ToastPosition) -> Self {
        self.position_hint = Some(position);
        self
    }

    /// Append an action. Up to [`MAX_TOAST_ACTIONS`] actions are kept; further
    /// additions are dropped (logged at `tracing::warn`).
    #[must_use]
    pub fn action(mut self, action: ToastAction) -> Self {
        if self.actions.len() < MAX_TOAST_ACTIONS {
            self.actions.push(action);
        } else {
            tracing::warn!(
                action_id = %action.id,
                "ToastBuilder: dropping action; max {MAX_TOAST_ACTIONS} reached",
            );
        }
        self
    }

    /// Set the dedup / replacement key. Subsequent toasts with the same group
    /// replace the prior one (sonner semantics).
    #[must_use]
    pub fn group(mut self, id: impl Into<String>) -> Self {
        self.group_id = Some(id.into());
        self
    }

    /// Register a callback invoked exactly once when the toast is dismissed.
    #[must_use]
    pub fn on_dismiss<F>(mut self, callback: F) -> Self
    where
        F: Fn(DismissReason) + Send + Sync + 'static,
    {
        self.on_dismiss = Some(Arc::new(callback));
        self
    }

    /// Read-only access to the toast title.
    #[inline]
    #[must_use]
    pub fn title_str(&self) -> &str {
        &self.title
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_documented_behavior() {
        let toast = Toast::new("Hello");
        assert_eq!(toast.title, "Hello");
        assert!(toast.body.is_none());
        assert!(toast.icon.is_none());
        assert_eq!(toast.severity, ToastSeverity::Info);
        assert_eq!(toast.duration, ToastDuration::Default);
        assert!(toast.position_hint.is_none());
        assert!(toast.actions.is_empty());
        assert!(toast.on_dismiss.is_none());
        assert!(toast.group_id.is_none());
    }

    #[test]
    fn severity_shortcuts_set_severity() {
        assert_eq!(Toast::info("a").severity, ToastSeverity::Info);
        assert_eq!(Toast::success("a").severity, ToastSeverity::Success);
        assert_eq!(Toast::warning("a").severity, ToastSeverity::Warning);
        assert_eq!(Toast::error("a").severity, ToastSeverity::Error);
    }

    #[test]
    fn body_icon_position_setters_work() {
        let toast = Toast::new("t")
            .body("body")
            .icon(ToastIcon::Default)
            .position_hint(ToastPosition::TopRight);
        assert_eq!(toast.body.as_deref(), Some("body"));
        assert_eq!(toast.icon, Some(ToastIcon::Default));
        assert_eq!(toast.position_hint, Some(ToastPosition::TopRight));
    }

    #[test]
    fn duration_setter_overrides_default() {
        let toast = Toast::new("t").duration(Duration::from_secs(7));
        assert_eq!(toast.duration, ToastDuration::Fixed(Duration::from_secs(7)));
    }

    #[test]
    fn persistent_overrides_duration() {
        let toast = Toast::new("t")
            .duration(Duration::from_secs(7))
            .persistent();
        assert_eq!(toast.duration, ToastDuration::Persistent);
    }

    #[test]
    fn group_setter() {
        let toast = Toast::new("t").group("save-status");
        assert_eq!(toast.group_id.as_deref(), Some("save-status"));
    }

    #[test]
    fn action_appends_up_to_max() {
        let mut toast = Toast::new("t");
        for i in 0..(MAX_TOAST_ACTIONS as i32 + 3) {
            toast = toast.action(ToastAction::primary(
                ActionId::from_string(format!("a{i}")),
                format!("Action {i}"),
            ));
        }
        assert_eq!(toast.actions.len(), MAX_TOAST_ACTIONS);
        assert_eq!(toast.actions[0].id.as_str(), "a0");
        assert_eq!(
            toast.actions[MAX_TOAST_ACTIONS - 1].id.as_str(),
            format!("a{}", MAX_TOAST_ACTIONS - 1),
        );
    }

    #[test]
    fn destructive_action_helper() {
        let action = ToastAction::destructive(ActionId::from_static("delete"), "Delete");
        assert!(action.destructive);
        assert!(!action.authentication_required);
        assert_eq!(action.id.as_str(), "delete");
    }

    #[test]
    fn require_auth_sets_flag() {
        let action = ToastAction::primary(ActionId::from_static("a"), "A").require_auth();
        assert!(action.authentication_required);
    }

    #[test]
    fn on_dismiss_stores_callback() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_for_cb = counter.clone();
        let toast = Toast::new("t").on_dismiss(move |_| {
            counter_for_cb.fetch_add(1, Ordering::Relaxed);
        });
        assert!(toast.on_dismiss.is_some());
        toast.on_dismiss.as_ref().unwrap()(DismissReason::Timeout);
        assert_eq!(counter.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn debug_does_not_panic_with_callback() {
        let toast = Toast::new("t").on_dismiss(|_| {});
        let s = format!("{toast:?}");
        assert!(s.contains("has_on_dismiss: true"));
    }

    #[test]
    fn severity_default_is_info() {
        assert_eq!(ToastSeverity::default(), ToastSeverity::Info);
    }

    #[test]
    fn duration_default_is_default_variant() {
        assert_eq!(ToastDuration::default(), ToastDuration::Default);
    }

    #[test]
    fn position_default_is_bottom_center() {
        assert_eq!(ToastPosition::default(), ToastPosition::BottomCenter);
    }

    #[test]
    fn action_id_round_trip() {
        let id = ActionId::from_string("foo".into());
        assert_eq!(id.as_str(), "foo");
        assert_eq!(format!("{id}"), "foo");
        let id_static = ActionId::from_static("bar");
        assert_eq!(id_static.as_str(), "bar");
    }

    #[test]
    fn symbol_name_from_static() {
        let s = SymbolName::from_static("checkmark.circle");
        assert_eq!(s.0.as_ref(), "checkmark.circle");
    }

    #[test]
    fn dismiss_reasons_equality() {
        assert_eq!(
            DismissReason::ActionTriggered(ActionId::from_static("a")),
            DismissReason::ActionTriggered(ActionId::from_static("a")),
        );
        assert_ne!(
            DismissReason::ActionTriggered(ActionId::from_static("a")),
            DismissReason::ActionTriggered(ActionId::from_static("b")),
        );
        assert_eq!(
            DismissReason::Replaced {
                by: ToastId::from_raw(3),
            },
            DismissReason::Replaced {
                by: ToastId::from_raw(3),
            },
        );
    }

    #[test]
    fn toast_event_eq() {
        assert_eq!(
            ToastEvent::Presented {
                id: ToastId::from_raw(1),
            },
            ToastEvent::Presented {
                id: ToastId::from_raw(1),
            },
        );
        assert_eq!(
            ToastEvent::PermissionChanged(PermissionStatus::Granted),
            ToastEvent::PermissionChanged(PermissionStatus::Granted),
        );
    }

    #[test]
    fn toast_clone() {
        let toast = Toast::new("t")
            .body("b")
            .action(ToastAction::primary(ActionId::from_static("a"), "A"));
        let clone = toast.clone();
        assert_eq!(clone.title, toast.title);
        assert_eq!(clone.actions.len(), 1);
    }
}

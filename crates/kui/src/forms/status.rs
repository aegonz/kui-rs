//! Roll-up status and update-policy enums for form controls and groups.

/// Aggregate validity of a control, group, or array.
///
/// Mirrors Angular Reactive Forms' `AbstractControl.status`. `Pending`
/// is reserved for asynchronous validation; controls with only
/// synchronous validators never emit it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormStatus {
    /// Sync validators passed AND any async validators have settled
    /// successfully (or none are configured).
    Valid,
    /// Parse failed or at least one validator failed.
    Invalid,
    /// An async validator is in flight. Treat the value as
    /// not-yet-trusted for downstream side effects.
    Pending,
}

/// When the control re-runs parse + validation and updates its
/// observable `value` slot.
///
/// Mirrors Angular's `AbstractControl.updateOn`. The default of `Blur`
/// matches Angular's most common ergonomic choice for free-text fields
/// — typing freely without thrashing downstream side effects, and
/// validating once the user commits the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateOn {
    /// Re-parse + re-validate on every text mutation. The `value`
    /// observable and any `on_valid_change` listeners fire per keystroke.
    Change,
    /// Re-parse + re-validate only on blur or an explicit
    /// [`commit`](super::FormControl::commit). Text remains live, but
    /// `value` only advances on commit.
    #[default]
    Blur,
    /// Submit-only commit policy. Like `Blur`, text remains live and
    /// validation runs on every keystroke, but the `value` observable
    /// and `on_valid_change` listeners only advance on an explicit
    /// [`commit`](super::FormControl::commit) — typically triggered by
    /// the Enter key wired through
    /// [`form_text_field`](super::text_field_adapter::form_text_field),
    /// or by a future `FormGroup::submit`.
    Submit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_on_default_is_blur() {
        assert_eq!(UpdateOn::default(), UpdateOn::Blur);
    }

    #[test]
    fn form_status_is_copy_and_equality() {
        let a = FormStatus::Valid;
        let b = a;
        assert_eq!(a, b);
        assert_ne!(FormStatus::Valid, FormStatus::Invalid);
        assert_ne!(FormStatus::Valid, FormStatus::Pending);
    }
}

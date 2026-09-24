use std::cell::RefCell;

use super::{AnimationChannel, AnimationPolicy, AnimationSpec, ResolvedAnimationSpec};

thread_local! {
    static TRANSACTION_STACK: RefCell<Vec<Transaction>> = const { RefCell::new(Vec::new()) };
}

/// AnimationSpec transaction inherited through view building.
#[derive(Debug, Clone, PartialEq)]
pub struct Transaction {
    animation: Option<AnimationSpec>,
    disables_animations: bool,
    policy: AnimationPolicy,
    policy_explicit: bool,
}

impl Transaction {
    /// Create a transaction with no explicit animation.
    #[inline]
    pub const fn new() -> Self {
        Self {
            animation: None,
            disables_animations: false,
            policy: AnimationPolicy::Normal,
            policy_explicit: false,
        }
    }

    /// Create a transaction with an explicit animation.
    #[inline]
    pub fn animated(animation: AnimationSpec) -> Self {
        Self {
            animation: Some(animation),
            disables_animations: false,
            policy: AnimationPolicy::Normal,
            policy_explicit: false,
        }
    }

    /// Create a transaction that disables animations.
    #[inline]
    pub const fn disabled() -> Self {
        Self {
            animation: None,
            disables_animations: true,
            policy: AnimationPolicy::Disabled,
            policy_explicit: true,
        }
    }

    /// Current animation, if any.
    #[inline]
    pub fn animation(&self) -> Option<&AnimationSpec> {
        self.animation.as_ref()
    }

    /// Set the animation.
    #[inline]
    #[must_use]
    pub fn with_animation(mut self, animation: Option<AnimationSpec>) -> Self {
        self.animation = animation;
        self
    }

    /// Whether the transaction disables animations.
    #[inline]
    pub const fn disables_animations(&self) -> bool {
        self.disables_animations
    }

    /// Set the disabled flag.
    #[inline]
    #[must_use]
    pub const fn with_disabled(mut self, disabled: bool) -> Self {
        self.disables_animations = disabled;
        self
    }

    /// Current policy.
    #[inline]
    pub const fn policy(&self) -> AnimationPolicy {
        self.policy
    }

    /// Set the policy.
    #[inline]
    #[must_use]
    pub const fn with_policy(mut self, policy: AnimationPolicy) -> Self {
        self.policy = policy;
        self.policy_explicit = true;
        self
    }

    /// Merge a child transaction over this transaction.
    pub fn merged(self, child: Self) -> Self {
        let policy = if child.policy_explicit {
            child.policy
        } else {
            self.policy
        };

        Self {
            animation: child.animation.or(self.animation),
            disables_animations: self.disables_animations || child.disables_animations,
            policy,
            policy_explicit: self.policy_explicit || child.policy_explicit,
        }
    }

    /// Resolve the effective animation for a visual channel.
    pub fn effective_animation(&self, channel: AnimationChannel) -> Option<ResolvedAnimationSpec> {
        if self.disables_animations {
            return None;
        }
        self.animation.clone()?.resolve(self.policy, channel)
    }
}

impl Default for Transaction {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

/// Return the transaction currently active on this thread, if any.
pub fn current_transaction() -> Option<Transaction> {
    TRANSACTION_STACK.with(|stack| stack.borrow().last().cloned())
}

/// Execute `f` with a transaction active on this thread.
///
/// # Batching guarantee
///
/// All reactive writes (`Binding::set`, `Binding::set_unchecked`,
/// `Binding::modify`, etc.) performed *synchronously* inside `f` collapse
/// into **one** subsequent `rebuild()` reconcile pass on the UI thread:
///
/// 1. Each write calls `DirtyRegistry::mark_dirty`, which dedupes by
///    [`ElementId`](crate::interaction::ElementId) and snapshots the
///    thread-local transaction (`current_transaction()`) into the
///    pending-transactions map (per-id transaction lists are merged via
///    [`Transaction::merged`] when drained).
/// 2. The redraw channel is bounded with `try_send`, so the first
///    write-while-clean wakes the render loop and subsequent writes
///    in the same tick silently no-op.
/// 3. The next `rebuild()` drains the *full* dirty set + pending
///    transactions in one shot and reconciles every affected subtree
///    against the merged transaction. A second redraw cannot interleave
///    because the channel is drained before the rebuild starts.
///
/// The guarantee covers writes that originate on the same OS thread
/// while the transaction guard is alive. Writes from background tasks
/// that complete after the guard has been dropped are *not* attached to
/// `transaction` — they reach the registry with the ambient (`None`)
/// transaction unless they re-enter their own `with_transaction` scope.
///
/// See [`reactive::dirty_registry`](crate::reactive::DirtyRegistry) for
/// the underlying primitives and `view_host/container.rs` `rebuild()` for
/// the consumer side.
pub fn with_transaction<R>(transaction: Transaction, f: impl FnOnce() -> R) -> R {
    struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            TRANSACTION_STACK.with(|stack| {
                stack.borrow_mut().pop();
            });
        }
    }

    TRANSACTION_STACK.with(|stack| {
        stack.borrow_mut().push(transaction);
    });
    let _guard = Guard;
    f()
}

/// Execute `f` with an explicit animation transaction.
#[inline]
pub fn with_animation<R>(animation: AnimationSpec, f: impl FnOnce() -> R) -> R {
    with_transaction(Transaction::animated(animation), f)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::animation::Curve;

    #[test]
    fn explicit_transaction_is_scoped() {
        assert!(current_transaction().is_none());

        let animation = AnimationSpec::linear(Duration::from_millis(10));
        with_animation(animation.clone(), || {
            assert_eq!(
                current_transaction()
                    .as_ref()
                    .and_then(Transaction::animation)
                    .cloned(),
                Some(animation.clone())
            );
        });

        assert!(current_transaction().is_none());
    }

    #[test]
    fn transaction_resolves_policy() {
        let tx = Transaction::animated(AnimationSpec::tween(
            Duration::from_millis(250),
            Curve::EaseOut,
        ))
        .with_policy(AnimationPolicy::ReducedMotion);
        let expected_opacity = AnimationSpec::linear(Duration::from_millis(100))
            .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity)
            .expect("normal policy resolves a validated animation");

        assert_eq!(tx.effective_animation(AnimationChannel::Motion), None);
        assert_eq!(
            tx.effective_animation(AnimationChannel::Opacity),
            Some(expected_opacity),
        );
    }

    #[test]
    fn writes_inside_with_transaction_collapse_into_one_pending_entry() {
        use crate::interaction::ElementId;
        use crate::reactive::DirtyRegistry;
        use std::sync::Arc;

        let registry = Arc::new(DirtyRegistry::new());
        let animation = AnimationSpec::linear(Duration::from_millis(120));
        let id = ElementId::new();

        // Three back-to-back writes inside the same with_transaction
        // scope must dedupe to one dirty id and one merged pending
        // transaction — that is the batching guarantee documented on
        // [`with_transaction`].
        with_animation(animation.clone(), || {
            registry.mark_dirty(id);
            registry.mark_dirty(id);
            registry.mark_dirty(id);
        });

        let pending = registry.take_pending_transactions();
        let dirty = registry.snapshot();
        assert_eq!(dirty.len(), 1);
        assert!(dirty.contains(&id));
        let tx = pending.get(&id).expect("pending transaction stored");
        assert_eq!(tx.animation().cloned(), Some(animation));
    }

    #[test]
    fn writes_outside_transaction_record_no_pending_entry() {
        use crate::interaction::ElementId;
        use crate::reactive::DirtyRegistry;
        use std::sync::Arc;

        let registry = Arc::new(DirtyRegistry::new());
        let id = ElementId::new();
        registry.mark_dirty(id);

        assert!(!registry.take_pending_transactions().contains_key(&id));
        assert!(registry.snapshot().contains(&id));
    }

    #[test]
    fn explicit_normal_policy_overrides_reduced_parent() {
        let parent = Transaction::animated(AnimationSpec::linear(Duration::from_millis(100)))
            .with_policy(AnimationPolicy::ReducedMotion);
        let child = Transaction::new().with_policy(AnimationPolicy::Normal);

        let merged = parent.merged(child);

        assert_eq!(merged.policy(), AnimationPolicy::Normal);
        assert!(
            merged
                .effective_animation(AnimationChannel::Motion)
                .is_some()
        );
    }
}

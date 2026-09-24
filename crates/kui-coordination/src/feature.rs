//! The `Feature` contract: a typed state machine + shared-state surface + roles.
//!
//! Everything here is pure and lock-free; the runtime lives in `session`.

use std::any::TypeId;

use smallvec::SmallVec;

use crate::scope::ScopeKey;

/// Stable identity of a feature *kind* (one per `Feature` impl).
///
/// Derived from the type's `TypeId`; cheap to hash/compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FeatureId(TypeId);

impl FeatureId {
    /// The `FeatureId` for feature type `F`.
    #[inline]
    #[must_use]
    pub fn of<F: Feature>() -> Self {
        Self(TypeId::of::<F>())
    }
}

/// A participant's part in a feature.
///
/// A small `Copy` enum in practice.
pub trait Role: Copy + Eq + std::hash::Hash + Send + Sync + 'static {}

/// The typed shared-state surface a session owns.
///
/// A struct of `Observable`s; implementors construct every field at its initial value.
pub trait SharedState: Send + Sync + 'static {
    /// Build the shared surface with every field at its initial value.
    fn new() -> Self;
}

/// The result of a transition.
///
/// An optional next state plus zero or more role-targeted effects; `next == None`
/// means the event was rejected (a no-op).
pub struct Outcome<F: Feature> {
    pub next: Option<F::State>,
    pub effects: SmallVec<[(F::Role, F::Effect); 2]>,
}

impl<F: Feature> Outcome<F> {
    /// No transition and no effects.
    #[inline]
    #[must_use]
    pub fn stay() -> Self {
        Self {
            next: None,
            effects: SmallVec::new(),
        }
    }

    /// Transition to `state` with no effects yet.
    #[inline]
    #[must_use]
    pub fn goto(state: F::State) -> Self {
        Self {
            next: Some(state),
            effects: SmallVec::new(),
        }
    }

    /// Append a role-targeted effect (builder style).
    #[inline]
    #[must_use]
    pub fn emit(mut self, role: F::Role, effect: F::Effect) -> Self {
        self.effects.push((role, effect));
        self
    }
}

/// Read-only context handed to `reduce`.
///
/// Exposes the instance scope, the roles currently present, and the shared surface;
/// no mutation or I/O, so `reduce` stays pure.
pub struct Cx<'a, F: Feature> {
    pub(crate) scope: ScopeKey,
    pub(crate) present: &'a [F::Role],
    pub(crate) shared: &'a F::Shared,
}

impl<F: Feature> Cx<'_, F> {
    /// This feature instance's scope.
    #[inline]
    #[must_use]
    pub fn scope(&self) -> ScopeKey {
        self.scope
    }

    /// Whether a participant for `role` is currently joined.
    #[inline]
    #[must_use]
    pub fn has_role(&self, role: F::Role) -> bool {
        self.present.contains(&role)
    }

    /// The shared-state surface (read fields via their `peek`).
    #[inline]
    #[must_use]
    pub fn shared(&self) -> &F::Shared {
        self.shared
    }
}

/// A feature: a typed state machine plus a typed shared surface plus roles.
pub trait Feature: Sized + 'static {
    type State: Clone + PartialEq + Send + Sync + 'static;
    type Event: Send + 'static;
    type Effect: Send + 'static;
    type Shared: SharedState;
    type Role: Role;

    /// The state a fresh session starts in.
    fn initial(scope: ScopeKey) -> Self::State;

    /// Pure, guarded transition.
    ///
    /// Return `Outcome::stay()` to reject an event.
    fn reduce(state: &Self::State, event: &Self::Event, cx: &Cx<Self>) -> Outcome<Self>;

    /// Roles that must be present for the machine to occupy `state`.
    ///
    /// The runtime rejects transitions into a state whose required roles are absent,
    /// and reverts to `initial` if a required role leaves. Default: none.
    fn required_roles(_state: &Self::State) -> &'static [Self::Role] {
        &[]
    }
}

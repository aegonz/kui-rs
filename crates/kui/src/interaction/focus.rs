//! Keyboard focus domain and traversal model.

use rustc_hash::FxHashMap;

use crate::interaction::ElementId;
use crate::overlay::OverlayId;

/// The part of the UI tree that owns keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FocusDomain {
    /// Focus is in the unified element tree, including mounted overlays.
    Main,
}

/// Direction for keyboard focus traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusDirection {
    /// Move to the next focusable target.
    Forward,
    /// Move to the previous focusable target.
    Backward,
}

/// Policy for whether a focused element should show visible focus chrome.
///
/// This is intentionally separate from semantic keyboard focus. Pointer input
/// can assign real focus for keyboard activation and accessibility continuity,
/// while the visual ring follows the input modality the same way native UI
/// frameworks and `:focus-visible` do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusIndicatorPolicy {
    /// Show focus chrome for keyboard, accessibility, and programmatic focus,
    /// but suppress it for direct pointer focus.
    #[default]
    Automatic,
    /// Always show focus chrome whenever the element is focused.
    Always,
    /// Never show framework focus chrome for this element.
    Never,
}

/// Policy for focus lost because a focused element temporarily became
/// non-focusable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusRestorePolicy {
    /// Clear focus normally and require a fresh user or programmatic focus
    /// request before keyboard input returns to the element.
    #[default]
    Clear,
    /// Restore focus to the same element once it becomes focusable again.
    ///
    /// The element still loses focus while non-focusable, so disabled controls
    /// never receive keyboard input or render stale focused state.
    RestoreWhenFocusable,
}

impl FocusRestorePolicy {
    /// Returns true when a temporarily non-focusable element should regain
    /// focus once it can focus again.
    #[inline]
    pub const fn restores_when_focusable(self) -> bool {
        matches!(self, Self::RestoreWhenFocusable)
    }
}

/// Describes whether an element participates in focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusBehavior {
    /// Element cannot receive focus.
    #[default]
    None,
    /// Element can receive focus.
    Focusable {
        /// Whether traversal with Tab should stop on this element.
        tab_stop: bool,
        /// Whether focus should be visibly indicated.
        indicator: FocusIndicatorPolicy,
    },
    /// Element is disabled and excluded from focus.
    Disabled,
    /// Element is a focus scope root: Tab traversal restricts to this
    /// element's subtree. Used by modal `BarrierElement`s so keyboard
    /// focus cannot leak from a blocking modal back into the user view.
    /// Later scope roots discovered during the focus-target walk
    /// override earlier ones — topmost modal wins.
    ScopeRoot,
}

impl FocusBehavior {
    /// Element is not focusable.
    #[inline]
    pub const fn none() -> Self {
        Self::None
    }

    /// Element can receive keyboard focus and participates in Tab traversal.
    #[inline]
    pub const fn focusable() -> Self {
        Self::Focusable {
            tab_stop: true,
            indicator: FocusIndicatorPolicy::Automatic,
        }
    }

    /// Element can receive programmatic focus but is skipped during Tab traversal.
    #[inline]
    pub const fn focusable_not_tab_stop() -> Self {
        Self::Focusable {
            tab_stop: false,
            indicator: FocusIndicatorPolicy::Automatic,
        }
    }

    /// Return a copy with a different visible-focus policy.
    #[inline]
    #[must_use]
    pub const fn with_indicator(self, indicator: FocusIndicatorPolicy) -> Self {
        match self {
            Self::Focusable { tab_stop, .. } => Self::Focusable {
                tab_stop,
                indicator,
            },
            Self::None | Self::Disabled | Self::ScopeRoot => self,
        }
    }

    /// Element is disabled and cannot receive focus.
    #[inline]
    pub const fn disabled() -> Self {
        Self::Disabled
    }

    /// Returns true when this element can receive keyboard focus.
    #[inline]
    pub const fn can_focus(self) -> bool {
        matches!(self, Self::Focusable { .. })
    }

    /// Returns true when this element should be included in Tab traversal.
    #[inline]
    pub const fn is_tab_stop(self) -> bool {
        matches!(self, Self::Focusable { tab_stop: true, .. })
    }

    /// Returns true when this element scopes Tab traversal to its
    /// subtree. Only modal `BarrierElement`s currently use this.
    #[inline]
    pub const fn is_scope_root(self) -> bool {
        matches!(self, Self::ScopeRoot)
    }

    /// Return the visible-focus policy for this element.
    #[inline]
    pub const fn indicator_policy(self) -> FocusIndicatorPolicy {
        match self {
            Self::Focusable { indicator, .. } => indicator,
            Self::None | Self::Disabled | Self::ScopeRoot => FocusIndicatorPolicy::Never,
        }
    }
}

/// A concrete focus target in a specific focus domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusedElement {
    /// Focus domain containing the target.
    pub domain: FocusDomain,
    /// Focused element identifier.
    pub element_id: ElementId,
    /// Path from that domain's root element to the focused element.
    pub path: Vec<usize>,
}

impl FocusedElement {
    /// Create a focused element descriptor.
    #[inline]
    pub fn new(domain: FocusDomain, element_id: ElementId, path: Vec<usize>) -> Self {
        Self {
            domain,
            element_id,
            path,
        }
    }
}

/// Result of a focus transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusChange {
    /// Previous focus target.
    pub old: Option<FocusedElement>,
    /// New focus target.
    pub new: Option<FocusedElement>,
    /// Whether the effective focus state changed.
    pub changed: bool,
    /// Whether the focused element target changed.
    pub target_changed: bool,
    /// Whether visible focus chrome changed for the current target.
    pub visibility_changed: bool,
    /// Whether the current target should show focus chrome.
    pub visible: bool,
}

/// Focus action produced when an overlay frame leaves the ordered chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OverlayFocusRestore {
    /// No focus action is required: the frame was absent, non-owning, or its
    /// restore obligation remains with another route.
    Unchanged,
    /// Restore the state in which no element was focused.
    Clear,
    /// Restore a concrete surviving opener.
    Restore(FocusedElement),
}

/// Central focus state for all focus domains.
#[derive(Debug, Default)]
pub struct FocusManager {
    focused: Option<FocusedElement>,
    focus_visible: bool,
    tab_order: FxHashMap<FocusDomain, Vec<FocusedElement>>,
    /// Ordered overlay focus frames, bottommost to topmost. Isolated routes
    /// restore their opener. Inherited routes retain non-restoring frames so
    /// focused upper content can defer a lower restoration; unfocused inherited
    /// routes do not shield it. Explicit opener-owner provenance repairs safe
    /// targets across middle removals and later policy transitions.
    saved: Vec<OverlayFocusFrame>,
}

#[derive(Debug)]
struct OverlayFocusFrame {
    id: OverlayId,
    opener: Option<FocusedElement>,
    /// Live overlay route that owned `opener`, if the opener was inside one.
    opener_owner: Option<OverlayId>,
    /// Whether this live route currently owns an isolated focus scope.
    owns_isolated_scope: bool,
    /// A lower frame's restoration obligation transferred to this route while
    /// it shielded that lower removal.
    deferred_restore: bool,
    /// Whether this route has ever owned an isolated focus scope. A route's
    /// first Inherit -> Isolated transition may refresh its mount-time opener;
    /// later re-isolation must preserve the original safe isolated snapshot.
    ever_isolated: bool,
}

impl FocusManager {
    /// Create an empty focus manager.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the current focus target.
    #[inline]
    pub fn focused(&self) -> Option<&FocusedElement> {
        self.focused.as_ref()
    }

    /// Return the current focus element id.
    #[inline]
    pub fn focused_element_id(&self) -> Option<ElementId> {
        self.focused.as_ref().map(|target| target.element_id)
    }

    /// Return whether the current focused target should show focus chrome.
    #[inline]
    pub const fn focus_visible(&self) -> bool {
        self.focus_visible
    }

    /// Replace the cached Tab traversal order for a focus domain.
    pub fn set_tab_order(&mut self, domain: FocusDomain, targets: Vec<FocusedElement>) {
        self.tab_order.insert(domain, targets);
    }

    /// Return the cached Tab traversal order for a focus domain.
    pub fn tab_order(&self, domain: FocusDomain) -> &[FocusedElement] {
        self.tab_order
            .get(&domain)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Return the next target in the cached Tab order.
    pub fn next_tab_target(
        &self,
        domain: FocusDomain,
        current: Option<&FocusedElement>,
        direction: FocusDirection,
    ) -> Option<FocusedElement> {
        let order = self.tab_order(domain);
        if order.is_empty() {
            return None;
        }

        let current_index = current.and_then(|target| {
            order.iter().position(|candidate| {
                candidate.element_id == target.element_id && candidate.path == target.path
            })
        });

        let next_index = match (direction, current_index) {
            (FocusDirection::Forward, Some(index)) => (index + 1) % order.len(),
            (FocusDirection::Backward, Some(0)) => order.len() - 1,
            (FocusDirection::Backward, Some(index)) => index - 1,
            (FocusDirection::Forward, None) => 0,
            (FocusDirection::Backward, None) => order.len() - 1,
        };

        order.get(next_index).cloned()
    }

    /// Set focus to a new target.
    pub fn set_focus(&mut self, target: FocusedElement, visible: bool) -> FocusChange {
        if self.focused.as_ref() == Some(&target) {
            let visibility_changed = self.focus_visible != visible;
            self.focus_visible = visible;
            return FocusChange {
                old: self.focused.clone(),
                new: self.focused.clone(),
                changed: visibility_changed,
                target_changed: false,
                visibility_changed,
                visible,
            };
        }

        let old = self.focused.replace(target.clone());
        self.focus_visible = visible;
        FocusChange {
            old,
            new: Some(target),
            changed: true,
            target_changed: true,
            visibility_changed: true,
            visible,
        }
    }

    /// Clear focus.
    pub fn clear_focus(&mut self) -> FocusChange {
        let old = self.focused.take();
        let changed = old.is_some();
        let visibility_changed = self.focus_visible;
        self.focus_visible = false;
        FocusChange {
            old,
            new: None,
            changed,
            target_changed: changed,
            visibility_changed,
            visible: false,
        }
    }

    /// Test helper that registers an already-isolated route with the current
    /// focus as its opener.
    #[cfg(test)]
    pub(crate) fn save_for_overlay(&mut self, id: OverlayId, opener_owner: Option<OverlayId>) {
        self.isolate_overlay(id, true, opener_owner);
    }

    /// Activate isolated focus ownership for a mounted route.
    ///
    /// `refresh_opener_from_current_focus` is true only when the current focus
    /// is known to be live and outside this route's content subtree. On the
    /// first isolation that target replaces the inherited guard's mount-time
    /// opener. Focus already inside the route is unsafe to snapshot because it
    /// will disappear with the route. Once a route has ever been isolated,
    /// later Isolated -> Inherit -> Isolated cycles always reactivate the
    /// original safe opener chain.
    pub(crate) fn isolate_overlay(
        &mut self,
        id: OverlayId,
        refresh_opener_from_current_focus: bool,
        current_focus_owner: Option<OverlayId>,
    ) {
        let current_focus = self.focused.clone();
        if let Some(frame) = self.saved.iter_mut().find(|frame| frame.id == id) {
            debug_assert!(
                !frame.owns_isolated_scope,
                "an isolated overlay focus scope may only be saved once"
            );
            if !frame.ever_isolated && !frame.deferred_restore && refresh_opener_from_current_focus
            {
                frame.opener = current_focus;
                frame.opener_owner = current_focus_owner;
            }
            frame.ever_isolated = true;
            frame.owns_isolated_scope = true;
            return;
        }
        self.register_overlay(id, true, current_focus_owner);
    }

    /// Register a newly mounted overlay route in z-order. Inherited routes do
    /// not own isolated restoration, but their frame records a safe predecessor
    /// in case their own focused content later disappears or they shield a lower
    /// route's restore obligation.
    pub(crate) fn register_overlay(
        &mut self,
        id: OverlayId,
        owns_isolated_scope: bool,
        opener_owner: Option<OverlayId>,
    ) {
        debug_assert!(
            self.saved.iter().all(|frame| frame.id != id),
            "an overlay route may only have one live focus frame"
        );
        self.saved.push(OverlayFocusFrame {
            id,
            opener: self.focused.clone(),
            opener_owner,
            owns_isolated_scope,
            deferred_restore: false,
            ever_isolated: owns_isolated_scope,
        });
    }

    /// Drain the registered frame for an overlay. The manager-only test form
    /// has no overlay ownership information, so isolated
    /// upper frames shield lower restoration while inherited upper frames do
    /// not. The container uses [`Self::restore_for_overlay_with_focus_owner`]
    /// to include live focused-route ownership.
    #[cfg(test)]
    pub(crate) fn restore_for_overlay(&mut self, id: OverlayId) -> OverlayFocusRestore {
        self.restore_for_overlay_with_focus_owner(id, None)
    }

    /// Drain a route frame with the identity of the route that currently owns
    /// focus, if any. Any isolated upper frame shields a lower removal. An
    /// inherited upper frame shields only while it owns focus; in that case it
    /// inherits the lower frame's opener and deferred restore obligation.
    pub(crate) fn restore_for_overlay_with_focus_owner(
        &mut self,
        id: OverlayId,
        focused_owner: Option<OverlayId>,
    ) -> OverlayFocusRestore {
        let Some((restore_now, clear_now, opener)) = self.remove_overlay_scope(id, focused_owner)
        else {
            return OverlayFocusRestore::Unchanged;
        };
        if clear_now {
            return OverlayFocusRestore::Clear;
        }
        if !restore_now {
            return OverlayFocusRestore::Unchanged;
        }
        opener.map_or(OverlayFocusRestore::Clear, OverlayFocusRestore::Restore)
    }

    /// Discard the snapshot for an overlay without changing current focus.
    ///
    /// Used when a live route relinquishes isolated focus ownership. The frame
    /// remains in the ordered chain. Its own isolated snapshot is discarded,
    /// while any lower restoration obligation previously transferred to this
    /// route remains intact.
    pub(crate) fn discard_for_overlay(&mut self, id: OverlayId) -> bool {
        let Some(frame) = self.saved.iter_mut().find(|frame| frame.id == id) else {
            return false;
        };
        if !frame.owns_isolated_scope {
            return false;
        }
        frame.owns_isolated_scope = false;
        true
    }

    /// Remove one ordered scope and repair upper opener dependencies.
    ///
    /// Any upper frame whose opener belonged to the removed route inherits that
    /// route's safe predecessor. A surviving isolated upper frame always defers
    /// a live restoration obligation. A surviving inherited frame does so only
    /// while it owns focus, and then carries the deferred obligation itself.
    /// If the removed route owns focus while an upper route shields its opener
    /// debt, focus clears immediately so it cannot dangle in the removed
    /// subtree. Otherwise restoration happens immediately even though
    /// non-owning inherited routes remain.
    fn remove_overlay_scope(
        &mut self,
        id: OverlayId,
        focused_owner: Option<OverlayId>,
    ) -> Option<(bool, bool, Option<FocusedElement>)> {
        let index = self.saved.iter().position(|frame| frame.id == id)?;
        let isolated_upper = self.saved[index + 1..]
            .iter()
            .find(|frame| frame.owns_isolated_scope)
            .map(|frame| frame.id);
        let focused_inherited_upper = focused_owner.is_some_and(|owner| {
            self.saved[index + 1..]
                .iter()
                .any(|frame| frame.id == owner && !frame.owns_isolated_scope)
        });
        let shield =
            isolated_upper.or_else(|| focused_inherited_upper.then_some(focused_owner).flatten());
        let removed = self.saved.remove(index);
        let removal_obligation = removed.owns_isolated_scope || focused_owner == Some(removed.id);

        for frame in &mut self.saved[index..] {
            if frame.opener_owner == Some(removed.id) {
                frame.opener = removed.opener.clone();
                frame.opener_owner = removed.opener_owner;
            }
        }

        if removal_obligation
            && let Some(shield) = shield
            && let Some(frame) = self.saved.iter_mut().find(|frame| frame.id == shield)
        {
            frame.opener = removed.opener.clone();
            frame.opener_owner = removed.opener_owner;
            frame.deferred_restore = true;
        }

        let restore_now = removal_obligation && shield.is_none();
        let clear_now = removal_obligation && shield.is_some() && focused_owner == Some(removed.id);
        Some((restore_now, clear_now, removed.opener))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(id: ElementId, path: &[usize]) -> FocusedElement {
        FocusedElement::new(FocusDomain::Main, id, path.to_vec())
    }

    #[test]
    fn scope_root_is_neither_focusable_nor_a_tab_stop() {
        // `ScopeRoot` exists only to scope Tab traversal during the
        // focus-target collection walk; it should not itself land on
        // any focus path.
        assert!(!FocusBehavior::ScopeRoot.can_focus());
        assert!(!FocusBehavior::ScopeRoot.is_tab_stop());
        assert!(FocusBehavior::ScopeRoot.is_scope_root());
        assert_eq!(
            FocusBehavior::ScopeRoot.indicator_policy(),
            FocusIndicatorPolicy::Never
        );
    }

    #[test]
    fn focus_behavior_reports_capabilities() {
        assert!(!FocusBehavior::none().can_focus());
        assert!(!FocusBehavior::none().is_tab_stop());
        assert!(FocusBehavior::focusable().can_focus());
        assert!(FocusBehavior::focusable().is_tab_stop());
        assert!(FocusBehavior::focusable_not_tab_stop().can_focus());
        assert!(!FocusBehavior::focusable_not_tab_stop().is_tab_stop());
        assert!(!FocusBehavior::disabled().can_focus());
        assert_eq!(
            FocusBehavior::focusable().indicator_policy(),
            FocusIndicatorPolicy::Automatic
        );
        assert_eq!(
            FocusBehavior::focusable()
                .with_indicator(FocusIndicatorPolicy::Always)
                .indicator_policy(),
            FocusIndicatorPolicy::Always
        );
        assert!(!FocusRestorePolicy::Clear.restores_when_focusable());
        assert!(FocusRestorePolicy::RestoreWhenFocusable.restores_when_focusable());
    }

    #[test]
    fn set_and_clear_focus_report_old_and_new_targets() {
        let mut manager = FocusManager::new();
        let first_id = ElementId::new();
        let second_id = ElementId::new();

        let first = target(first_id, &[0]);
        let change = manager.set_focus(first.clone(), true);
        assert!(change.changed);
        assert!(change.target_changed);
        assert!(change.visibility_changed);
        assert!(change.old.is_none());
        assert_eq!(change.new, Some(first.clone()));
        assert_eq!(manager.focused(), Some(&first));
        assert!(manager.focus_visible());

        let unchanged = manager.set_focus(first.clone(), true);
        assert!(!unchanged.changed);
        assert_eq!(manager.focused_element_id(), Some(first_id));

        let visibility_change = manager.set_focus(first.clone(), false);
        assert!(visibility_change.changed);
        assert!(!visibility_change.target_changed);
        assert!(visibility_change.visibility_changed);
        assert!(!manager.focus_visible());

        let second = target(second_id, &[1]);
        let change = manager.set_focus(second.clone(), true);
        assert!(change.changed);
        assert!(change.target_changed);
        assert_eq!(change.old, Some(first));
        assert_eq!(change.new, Some(second.clone()));

        let change = manager.clear_focus();
        assert!(change.changed);
        assert!(change.target_changed);
        assert_eq!(change.old, Some(second));
        assert!(change.new.is_none());
        assert!(manager.focused().is_none());
    }

    #[test]
    fn cached_tab_order_wraps_in_both_directions() {
        let mut manager = FocusManager::new();
        let first_id = ElementId::new();
        let second_id = ElementId::new();
        let first = target(first_id, &[0]);
        let second = target(second_id, &[1]);
        manager.set_tab_order(FocusDomain::Main, vec![first.clone(), second.clone()]);

        assert_eq!(
            manager.next_tab_target(FocusDomain::Main, None, FocusDirection::Forward),
            Some(first.clone())
        );
        assert_eq!(
            manager.next_tab_target(FocusDomain::Main, Some(&first), FocusDirection::Forward),
            Some(second.clone())
        );
        assert_eq!(
            manager.next_tab_target(FocusDomain::Main, Some(&second), FocusDirection::Forward),
            Some(first.clone())
        );
        assert_eq!(
            manager.next_tab_target(FocusDomain::Main, Some(&first), FocusDirection::Backward),
            Some(second)
        );
    }

    #[test]
    fn cached_tab_order_is_unified_tree_scoped() {
        let mut manager = FocusManager::new();
        let first = target(ElementId::new(), &[0]);
        let second = target(ElementId::new(), &[2]);
        manager.set_tab_order(FocusDomain::Main, vec![first.clone(), second.clone()]);

        assert_eq!(
            manager.next_tab_target(FocusDomain::Main, None, FocusDirection::Forward),
            Some(first.clone())
        );
        assert_eq!(
            manager.next_tab_target(FocusDomain::Main, Some(&first), FocusDirection::Forward),
            Some(second)
        );
    }

    #[test]
    fn removing_lower_overlay_scope_splices_its_opener_into_the_upper_scope() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let upper_focus = target(ElementId::new(), &[1, 1]);
        let lower = OverlayId(1);
        let upper = OverlayId(2);

        manager.set_focus(opener.clone(), true);
        manager.save_for_overlay(lower, None);
        manager.set_focus(lower_focus, true);
        manager.save_for_overlay(upper, Some(lower));
        manager.set_focus(upper_focus.clone(), true);

        assert_eq!(
            manager.restore_for_overlay(lower),
            OverlayFocusRestore::Unchanged,
            "removing a lower scope must not request focus restoration while an upper scope survives"
        );
        assert_eq!(manager.focused(), Some(&upper_focus));
        assert_eq!(
            manager.restore_for_overlay(upper),
            OverlayFocusRestore::Restore(opener),
            "the surviving upper scope must inherit the removed lower scope's opener"
        );
    }

    #[test]
    fn topmost_overlay_scopes_restore_in_lifo_order() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let upper_focus = target(ElementId::new(), &[1, 1]);
        let lower = OverlayId(3);
        let upper = OverlayId(4);

        manager.set_focus(opener.clone(), true);
        manager.save_for_overlay(lower, None);
        manager.set_focus(lower_focus.clone(), true);
        manager.save_for_overlay(upper, Some(lower));
        manager.set_focus(upper_focus, true);

        assert_eq!(
            manager.restore_for_overlay(upper),
            OverlayFocusRestore::Restore(lower_focus)
        );
        assert_eq!(
            manager.restore_for_overlay(lower),
            OverlayFocusRestore::Restore(opener)
        );
    }

    #[test]
    fn discarding_lower_overlay_scope_keeps_it_in_the_live_restore_chain() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let lower = OverlayId(5);
        let upper = OverlayId(6);

        manager.set_focus(opener.clone(), true);
        manager.save_for_overlay(lower, None);
        manager.set_focus(lower_focus.clone(), true);
        manager.save_for_overlay(upper, Some(lower));

        assert!(manager.discard_for_overlay(lower));
        assert_eq!(
            manager.restore_for_overlay(upper),
            OverlayFocusRestore::Restore(lower_focus),
            "the upper scope must still restore into the live lower route after it relinquishes isolation"
        );
        assert_eq!(
            manager.restore_for_overlay(lower),
            OverlayFocusRestore::Unchanged,
            "the inherited lower route must drain its old scope without restoring the stale isolated opener"
        );
    }

    #[test]
    fn discarded_upper_scope_still_shields_lower_removal_while_live() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let upper_focus = target(ElementId::new(), &[1, 1]);
        let lower = OverlayId(7);
        let upper = OverlayId(8);

        manager.set_focus(opener.clone(), true);
        manager.save_for_overlay(lower, None);
        manager.set_focus(lower_focus, true);
        manager.save_for_overlay(upper, Some(lower));
        manager.set_focus(upper_focus.clone(), true);

        assert!(manager.discard_for_overlay(upper));
        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(lower, Some(upper)),
            OverlayFocusRestore::Unchanged,
            "a live inherited upper route must keep lower-scope removal from restoring focus"
        );
        assert_eq!(manager.focused(), Some(&upper_focus));
        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(upper, Some(upper)),
            OverlayFocusRestore::Restore(opener),
            "the focused inherited upper route must discharge the lower scope's deferred opener"
        );
    }

    #[test]
    fn unfocused_inherited_upper_route_does_not_shield_lower_restoration() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let lower = OverlayId(12);
        let upper = OverlayId(13);

        manager.set_focus(opener.clone(), true);
        manager.save_for_overlay(lower, None);
        manager.set_focus(lower_focus, true);
        manager.register_overlay(upper, false, Some(lower));

        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(lower, Some(lower)),
            OverlayFocusRestore::Restore(opener),
            "an inherited upper route that does not own focus must not suppress the lower isolated route's restoration"
        );
    }

    #[test]
    fn focused_inherited_upper_route_defers_lower_restoration_until_its_removal() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let upper_focus = target(ElementId::new(), &[1, 1]);
        let lower = OverlayId(14);
        let upper = OverlayId(15);

        manager.set_focus(opener.clone(), true);
        manager.save_for_overlay(lower, None);
        manager.set_focus(lower_focus, true);
        manager.register_overlay(upper, false, Some(lower));
        manager.set_focus(upper_focus, true);

        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(lower, Some(upper)),
            OverlayFocusRestore::Unchanged,
            "focused inherited upper content must shield the lower removal"
        );
        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(upper, Some(upper)),
            OverlayFocusRestore::Restore(opener),
            "removing the focused inherited upper route must complete the deferred restore"
        );
    }

    #[test]
    fn deferred_inherited_restore_is_cancelled_when_focus_leaves_the_route() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0, 0]);
        let upper_focus = target(ElementId::new(), &[1, 1]);
        let later_external = target(ElementId::new(), &[0, 1]);
        let lower = OverlayId(16);
        let upper = OverlayId(17);

        manager.set_focus(opener, true);
        manager.save_for_overlay(lower, None);
        manager.register_overlay(upper, false, None);
        manager.set_focus(upper_focus, true);
        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(lower, Some(upper)),
            OverlayFocusRestore::Unchanged
        );

        manager.set_focus(later_external.clone(), true);
        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(upper, None),
            OverlayFocusRestore::Unchanged,
            "a non-isolated route must not discharge deferred restoration after it stops owning focus"
        );
        assert_eq!(manager.focused(), Some(&later_external));
    }

    #[test]
    fn inherited_debt_survives_upper_route_relinquishing_isolation() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let upper_focus = target(ElementId::new(), &[1, 1]);
        let lower = OverlayId(18);
        let upper = OverlayId(19);

        manager.set_focus(opener.clone(), true);
        manager.save_for_overlay(lower, None);
        manager.set_focus(lower_focus, true);
        manager.save_for_overlay(upper, Some(lower));
        manager.set_focus(upper_focus, true);

        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(lower, Some(upper)),
            OverlayFocusRestore::Unchanged
        );
        assert!(manager.discard_for_overlay(upper));
        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(upper, Some(upper)),
            OverlayFocusRestore::Restore(opener),
            "Isolated -> Inherit must clear only the upper route's own scope, not lower restore debt"
        );
    }

    #[test]
    fn removing_plain_inherited_lower_route_preserves_upper_isolated_opener() {
        let mut manager = FocusManager::new();
        let lower_mount_focus = target(ElementId::new(), &[0, 0]);
        let upper_opener = target(ElementId::new(), &[0, 1]);
        let lower = OverlayId(20);
        let upper = OverlayId(21);

        manager.set_focus(lower_mount_focus, true);
        manager.register_overlay(lower, false, None);
        manager.set_focus(upper_opener.clone(), true);
        manager.save_for_overlay(upper, None);

        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(lower, Some(upper)),
            OverlayFocusRestore::Unchanged
        );
        assert_eq!(
            manager.restore_for_overlay(upper),
            OverlayFocusRestore::Restore(upper_opener),
            "a non-restoring lower frame must not overwrite the upper isolated route's own opener"
        );
    }

    #[test]
    fn removing_inherited_middle_route_repairs_upper_opener_owned_by_it() {
        let mut manager = FocusManager::new();
        let base_opener = target(ElementId::new(), &[0]);
        let middle_focus = target(ElementId::new(), &[1, 0]);
        let upper = OverlayId(24);
        let middle = OverlayId(25);

        manager.set_focus(base_opener.clone(), true);
        manager.register_overlay(middle, false, None);
        manager.set_focus(middle_focus, true);
        manager.save_for_overlay(upper, Some(middle));

        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(middle, Some(upper)),
            OverlayFocusRestore::Unchanged
        );
        assert_eq!(
            manager.restore_for_overlay(upper),
            OverlayFocusRestore::Restore(base_opener),
            "an upper isolated route whose opener belonged to the removed inherited route must inherit its safe predecessor"
        );
    }

    #[test]
    fn focused_removed_route_clears_immediately_while_isolated_upper_holds_debt() {
        let mut manager = FocusManager::new();
        let base_opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let lower = OverlayId(26);
        let upper = OverlayId(27);

        manager.set_focus(base_opener.clone(), true);
        manager.register_overlay(lower, false, None);
        manager.set_focus(lower_focus, true);
        manager.register_overlay(upper, true, Some(lower));

        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(lower, Some(lower)),
            OverlayFocusRestore::Clear,
            "focus must leave disappearing lower content even while the upper isolated route defers its opener"
        );
        manager.clear_focus();
        assert_eq!(
            manager.restore_for_overlay(upper),
            OverlayFocusRestore::Restore(base_opener),
            "the upper isolated route must retain and discharge the transferred opener debt"
        );
    }

    #[test]
    fn immediate_lower_restore_repairs_future_upper_isolation_opener() {
        let mut manager = FocusManager::new();
        let base_opener = target(ElementId::new(), &[0]);
        let lower_focus = target(ElementId::new(), &[1, 0]);
        let upper_focus = target(ElementId::new(), &[1, 1]);
        let lower = OverlayId(22);
        let upper = OverlayId(23);

        manager.set_focus(base_opener.clone(), true);
        manager.save_for_overlay(lower, None);
        manager.set_focus(lower_focus, true);
        manager.register_overlay(upper, false, Some(lower));

        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(lower, Some(lower)),
            OverlayFocusRestore::Restore(base_opener.clone())
        );
        manager.set_focus(upper_focus, true);
        manager.isolate_overlay(upper, false, Some(upper));
        assert_eq!(
            manager.restore_for_overlay_with_focus_owner(upper, Some(upper)),
            OverlayFocusRestore::Restore(base_opener),
            "a future first isolation from focused route content must retain the repaired surviving opener"
        );
    }

    #[test]
    fn inherited_guard_can_be_reisolated_without_losing_its_original_opener() {
        let mut manager = FocusManager::new();
        let opener = target(ElementId::new(), &[0]);
        let overlay_focus = target(ElementId::new(), &[1, 0]);
        let overlay = OverlayId(9);

        manager.set_focus(opener.clone(), true);
        manager.save_for_overlay(overlay, None);
        manager.set_focus(overlay_focus, true);
        assert!(manager.discard_for_overlay(overlay));

        manager.save_for_overlay(overlay, Some(overlay));

        assert_eq!(
            manager.restore_for_overlay(overlay),
            OverlayFocusRestore::Restore(opener),
            "re-isolating a live route must reactivate its original safe opener instead of snapshotting its own content"
        );
    }

    #[test]
    fn first_isolation_of_inherited_guard_snapshots_current_external_focus() {
        let mut manager = FocusManager::new();
        let mount_opener = target(ElementId::new(), &[0, 0]);
        let current_external = target(ElementId::new(), &[0, 1]);
        let overlay = OverlayId(10);

        manager.set_focus(mount_opener, true);
        manager.register_overlay(overlay, false, None);
        manager.set_focus(current_external.clone(), true);

        manager.isolate_overlay(overlay, true, None);

        assert_eq!(
            manager.restore_for_overlay(overlay),
            OverlayFocusRestore::Restore(current_external),
            "the first Inherit -> Isolated transition must restore the external target focused immediately before isolation"
        );
    }

    #[test]
    fn first_isolation_of_inherited_guard_keeps_safe_opener_when_focus_is_inside() {
        let mut manager = FocusManager::new();
        let mount_opener = target(ElementId::new(), &[0]);
        let overlay_focus = target(ElementId::new(), &[1, 0]);
        let overlay = OverlayId(11);

        manager.set_focus(mount_opener.clone(), true);
        manager.register_overlay(overlay, false, None);
        manager.set_focus(overlay_focus, true);

        manager.isolate_overlay(overlay, false, Some(overlay));

        assert_eq!(
            manager.restore_for_overlay(overlay),
            OverlayFocusRestore::Restore(mount_opener),
            "isolation must not snapshot focused content that will disappear with the route"
        );
    }
}

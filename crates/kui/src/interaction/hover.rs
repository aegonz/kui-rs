//! Centralized hover-state tracker.
//!
//! `ViewContainer` resolves hover across the unified user-view and overlay
//! element tree. `HoverTracker` enforces these invariants:
//!
//! 1. When the topmost interactive element under the cursor changes, the
//!    previously hovered element receives `MouseLeft` and the new one
//!    receives `PointerEntered`.
//! 2. Successive `MouseMoved` events that resolve to the same element do
//!    not re-fire `PointerEntered`.
//! 3. When the cursor leaves the host (window) or the host loses focus,
//!    the cached hover target receives `MouseLeft`.
//!
//! The active and passive hover paths share this state machine so their
//! transition behavior cannot silently drift.

use std::sync::Arc;

use smallvec::SmallVec;

use crate::interaction::ElementId;

const HOVER_PATH_INLINE: usize = 16;

/// Owned path storage for hover routing.
///
/// Spatial indices already own paths in `Arc<[usize]>`; translated-scroll hit
/// results move that shared path directly into the tracker. Recursive hits use
/// inline storage for normal UI depths. Both representations clone without a
/// heap allocation on the steady-state pointer path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverPath(HoverPathStorage);

#[derive(Debug, Clone, PartialEq, Eq)]
enum HoverPathStorage {
    Shared(Arc<[usize]>),
    Local(SmallVec<[usize; HOVER_PATH_INLINE]>),
}

impl HoverPath {
    #[inline]
    pub fn as_slice(&self) -> &[usize] {
        match &self.0 {
            HoverPathStorage::Shared(path) => path,
            HoverPathStorage::Local(path) => path.as_slice(),
        }
    }

    #[inline]
    pub(crate) fn from_shared(path: Arc<[usize]>) -> Self {
        Self(HoverPathStorage::Shared(path))
    }

    #[inline]
    pub(crate) fn from_local(path: SmallVec<[usize; HOVER_PATH_INLINE]>) -> Self {
        Self(HoverPathStorage::Local(path))
    }
}

impl From<Vec<usize>> for HoverPath {
    fn from(path: Vec<usize>) -> Self {
        Self(HoverPathStorage::Local(SmallVec::from_vec(path)))
    }
}

/// Records which element is currently under the cursor for one event-routing tree.
#[derive(Debug, Default, Clone)]
pub struct HoverTracker {
    cached_path: Option<HoverPath>,
    cached_id: Option<ElementId>,
}

/// Output of `HoverTracker::apply_hit`. The router dispatches the
/// synthesized events to the listed paths.
#[derive(Debug, Default)]
pub struct HoverTransition {
    /// Path of the previously hovered element that must receive `MouseLeft`.
    pub leave: Option<HoverPath>,
    /// Cursor position for the newly hovered element's `PointerEntered`.
    ///
    /// The new target path is kept in the tracker's cached path so hot-path
    /// callers can borrow it without cloning.
    pub enter: Option<HoverEnter>,
}

/// Information for synthesizing `PointerEntered`.
#[derive(Debug, Clone, PartialEq)]
pub struct HoverEnter {
    pub x: f32,
    pub y: f32,
}

impl HoverTransition {
    /// True when no synthesized events are needed.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.leave.is_none() && self.enter.is_none()
    }
}

impl HoverTracker {
    #[inline]
    pub const fn new() -> Self {
        Self {
            cached_path: None,
            cached_id: None,
        }
    }

    /// Path of the currently cached hover target, if any.
    #[inline]
    pub fn path(&self) -> Option<&[usize]> {
        self.cached_path.as_ref().map(HoverPath::as_slice)
    }

    /// Cheaply clone the current path into dispatch-local storage. Shared
    /// paths only increment an Arc refcount; normal local paths stay inline.
    #[inline]
    pub fn cloned_path(&self) -> Option<HoverPath> {
        self.cached_path.clone()
    }

    /// Element id of the currently cached hover target, if any.
    #[inline]
    pub fn id(&self) -> Option<ElementId> {
        self.cached_id
    }

    /// Update the cache to reflect a new hit-test result and return the
    /// `MouseLeft` / `PointerEntered` events that the caller must dispatch.
    ///
    /// The caller is responsible for translating each path into an element
    /// reference and absolute bounds, then calling `on_event` on it.
    pub fn apply_hit(
        &mut self,
        x: f32,
        y: f32,
        hit: Option<(ElementId, HoverPath)>,
    ) -> HoverTransition {
        let new_id = hit.as_ref().map(|(id, _)| *id);
        if self.cached_id == new_id {
            return HoverTransition::default();
        }

        let leave = self.cached_path.take();
        self.cached_id = new_id;
        let enter = match hit {
            Some((_, path)) => {
                self.cached_path = Some(path);
                Some(HoverEnter { x, y })
            }
            None => {
                self.cached_path = None;
                None
            }
        };

        HoverTransition { leave, enter }
    }

    /// Drop the cache and return the previously cached path, so the caller
    /// can synthesize `MouseLeft`. Used when the cursor leaves the host or
    /// the host loses focus.
    pub fn take_for_clear(&mut self) -> Option<HoverPath> {
        self.cached_id = None;
        self.cached_path.take()
    }

    /// Drop the cache without producing a transition. Used after the
    /// caller has already synthesized `MouseLeft` through a different path
    /// (for example, by broadcasting `MouseLeft` to the entire subtree).
    #[inline]
    pub fn reset(&mut self) {
        self.cached_id = None;
        self.cached_path = None;
    }

    /// Replace the cached path while keeping the cached id. Used by routers
    /// that have already determined the still-hovered element survived a
    /// rebuild but want to refresh its path indices.
    #[inline]
    pub fn set_path(&mut self, path: Option<HoverPath>) {
        self.cached_path = path;
    }

    /// Replace the cached id and path together. Useful after a re-hit-test
    /// where the caller has already dispatched any necessary synthesized
    /// events (e.g. `refresh_hover_path_after_layout`).
    #[inline]
    pub fn set(&mut self, id: Option<ElementId>, path: Option<HoverPath>) {
        self.cached_id = id;
        self.cached_path = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elem() -> ElementId {
        ElementId::new()
    }

    #[test]
    fn fresh_tracker_has_no_state() {
        let t = HoverTracker::new();
        assert!(t.path().is_none());
        assert!(t.id().is_none());
    }

    #[test]
    fn first_hover_emits_enter_only() {
        let mut t = HoverTracker::new();
        let id = elem();
        let tr = t.apply_hit(10.0, 20.0, Some((id, vec![0, 1].into())));
        assert!(tr.leave.is_none());
        let enter = tr.enter.expect("enter");
        assert!((enter.x - 10.0).abs() < f32::EPSILON);
        assert!((enter.y - 20.0).abs() < f32::EPSILON);
        assert_eq!(t.id(), Some(id));
        assert_eq!(t.path(), Some(&[0_usize, 1][..]));
    }

    #[test]
    fn moving_to_same_target_is_idempotent() {
        let mut t = HoverTracker::new();
        let id = elem();
        t.apply_hit(0.0, 0.0, Some((id, vec![0].into())));
        let tr = t.apply_hit(5.0, 5.0, Some((id, vec![0].into())));
        assert!(tr.is_empty());
    }

    #[test]
    fn switching_target_emits_leave_then_enter() {
        let mut t = HoverTracker::new();
        let a = elem();
        let b = elem();
        t.apply_hit(0.0, 0.0, Some((a, vec![0].into())));
        let tr = t.apply_hit(1.0, 2.0, Some((b, vec![1, 2].into())));
        assert_eq!(tr.leave.unwrap().as_slice(), &[0]);
        let enter = tr.enter.expect("enter");
        assert!((enter.x - 1.0).abs() < f32::EPSILON);
        assert!((enter.y - 2.0).abs() < f32::EPSILON);
        assert_eq!(t.id(), Some(b));
        assert_eq!(t.path(), Some(&[1_usize, 2][..]));
    }

    #[test]
    fn moving_off_to_nothing_emits_leave_only() {
        let mut t = HoverTracker::new();
        let id = elem();
        t.apply_hit(0.0, 0.0, Some((id, vec![3].into())));
        let tr = t.apply_hit(5.0, 5.0, None);
        assert_eq!(tr.leave.unwrap().as_slice(), &[3]);
        assert!(tr.enter.is_none());
        assert!(t.id().is_none());
        assert!(t.path().is_none());
    }

    #[test]
    fn moving_from_nothing_to_nothing_is_idempotent() {
        let mut t = HoverTracker::new();
        let tr = t.apply_hit(0.0, 0.0, None);
        assert!(tr.is_empty());
    }

    #[test]
    fn take_for_clear_drops_cache_and_returns_path() {
        let mut t = HoverTracker::new();
        let id = elem();
        t.apply_hit(0.0, 0.0, Some((id, vec![5].into())));
        let prev = t.take_for_clear();
        assert_eq!(prev.unwrap().as_slice(), &[5]);
        assert!(t.id().is_none());
        assert!(t.path().is_none());
    }

    #[test]
    fn take_for_clear_on_empty_tracker_returns_none() {
        let mut t = HoverTracker::new();
        assert!(t.take_for_clear().is_none());
    }

    #[test]
    fn reset_drops_cache_silently() {
        let mut t = HoverTracker::new();
        t.apply_hit(0.0, 0.0, Some((elem(), vec![1].into())));
        t.reset();
        assert!(t.id().is_none());
        assert!(t.path().is_none());
    }

    #[test]
    fn set_replaces_cache() {
        let mut t = HoverTracker::new();
        let id = elem();
        t.set(Some(id), Some(vec![7].into()));
        assert_eq!(t.id(), Some(id));
        assert_eq!(t.path(), Some(&[7_usize][..]));
    }

    #[test]
    fn set_path_keeps_id() {
        let mut t = HoverTracker::new();
        let id = elem();
        t.apply_hit(0.0, 0.0, Some((id, vec![0].into())));
        t.set_path(Some(vec![1, 2].into()));
        assert_eq!(t.id(), Some(id));
        assert_eq!(t.path(), Some(&[1_usize, 2][..]));
    }
}

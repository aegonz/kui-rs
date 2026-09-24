//! Exact, transactional dependency ownership for reactive scopes.
//!
//! A committed set owns one non-cloneable lease per source. A replacement
//! capture keeps every committed lease alive while it records reads, installs
//! new source edges atomically with their snapshots, and either commits the
//! diff or drops only those new edges on unwind.

#![allow(
    dead_code,
    reason = "Task 2 lands the graph core before Tasks 3-5 connect its publishers and scopes"
)]

use std::fmt;
use std::num::NonZeroU64;
use std::sync::Weak;
use std::sync::atomic::{AtomicU64, Ordering};

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::component::{BuildContext, DirtyKind};
use crate::interaction::ElementId;
use crate::reactive::DirtyRegistry;
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use crate::reactive::diagnostics::GraphDiagnosticsRecorder;

const INLINE_DEPENDENCIES: usize = 8;

fn next_nonzero(counter: &AtomicU64, identity: &str) -> NonZeroU64 {
    let previous = counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .unwrap_or_else(|_| panic!("{identity} identity space exhausted"));
    let raw = previous
        .checked_add(1)
        .expect("successful counter update must have a non-overflowing successor");
    NonZeroU64::new(raw).expect("identity counters start above zero")
}

/// Process-unique, never-recycled publisher identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SourceId(NonZeroU64);

impl SourceId {
    #[inline]
    pub(crate) fn new() -> Self {
        static LAST_SOURCE_ID: AtomicU64 = AtomicU64::new(0);
        Self(next_nonzero(&LAST_SOURCE_ID, "reactive source"))
    }

    #[inline]
    pub(crate) const fn raw(self) -> u64 {
        self.0.get()
    }
}

/// Process-unique, never-recycled ownership token for one publisher edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SubscriptionToken(NonZeroU64);

impl SubscriptionToken {
    #[inline]
    pub(crate) fn new() -> Self {
        static LAST_SUBSCRIPTION_TOKEN: AtomicU64 = AtomicU64::new(0);
        Self(next_nonzero(
            &LAST_SUBSCRIPTION_TOKEN,
            "reactive subscription",
        ))
    }

    #[inline]
    pub(crate) const fn raw(self) -> u64 {
        self.0.get()
    }
}

/// Stable identity used to deduplicate one source within a scope pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct DependencyKey(SourceId);

impl DependencyKey {
    #[inline]
    pub(crate) const fn new(source_id: SourceId) -> Self {
        Self(source_id)
    }

    #[inline]
    pub(crate) const fn source_id(self) -> SourceId {
        self.0
    }
}

/// Exact notification route owned by one dependency lease.
#[derive(Clone)]
pub(crate) struct SubscriberTarget {
    element_id: ElementId,
    dirty_registry: Weak<DirtyRegistry>,
    dirty_kind: DirtyKind,
    accessibility_changed: bool,
}

impl SubscriberTarget {
    /// Build an exact route to one retained element in this window.
    pub(crate) fn for_element(
        element_id: ElementId,
        context: &BuildContext<'_>,
        dirty_kind: DirtyKind,
    ) -> Self {
        let registry = context
            .dirty_registry()
            .expect("direct reactive consumers require a configured DirtyRegistry");
        Self::new(element_id, std::sync::Arc::downgrade(registry), dirty_kind)
    }

    #[inline]
    pub(crate) const fn new(
        element_id: ElementId,
        dirty_registry: Weak<DirtyRegistry>,
        dirty_kind: DirtyKind,
    ) -> Self {
        Self {
            element_id,
            dirty_registry,
            dirty_kind,
            accessibility_changed: false,
        }
    }

    /// Also invalidate this element's semantic projection when the source
    /// changes. This composes with a paint-only route so visual controls can
    /// skip rebuild/layout without leaving assistive technology stale.
    #[inline]
    pub(crate) const fn with_accessibility(mut self) -> Self {
        self.accessibility_changed = true;
        self
    }

    #[inline]
    pub(crate) const fn element_id(&self) -> ElementId {
        self.element_id
    }

    #[inline]
    pub(crate) const fn dirty_kind(&self) -> DirtyKind {
        self.dirty_kind
    }

    #[inline]
    pub(crate) fn is_alive(&self) -> bool {
        self.dirty_registry.strong_count() != 0
    }

    #[inline]
    pub(crate) fn mark_dirty(&self) {
        if let Some(registry) = self.dirty_registry.upgrade() {
            if self.accessibility_changed {
                registry.mark_dirty_with_kind_and_accessibility(self.element_id, self.dirty_kind);
            } else {
                registry.mark_dirty_with_kind(self.element_id, self.dirty_kind);
            }
        }
    }
}

impl fmt::Debug for SubscriberTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriberTarget")
            .field("element_id", &self.element_id)
            .field("dirty_kind", &self.dirty_kind)
            .field("accessibility_changed", &self.accessibility_changed)
            .field("registry_alive", &self.is_alive())
            .finish()
    }
}

/// Type-erased publisher-side owner of subscription routes.
pub(crate) trait SubscriptionOwner: Send + Sync + 'static {
    /// Remove exactly `token` if it still belongs to `key`.
    fn detach(&self, key: DependencyKey, token: SubscriptionToken);
}

/// Non-cloneable ownership of one exact publisher route.
#[must_use = "dropping the dependency lease detaches its publisher route"]
pub(crate) struct DependencyLease {
    key: DependencyKey,
    token: SubscriptionToken,
    owner: Weak<dyn SubscriptionOwner>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    diagnostics: Option<GraphDiagnosticsRecorder>,
}

impl DependencyLease {
    #[inline]
    pub(crate) fn new(
        key: DependencyKey,
        token: SubscriptionToken,
        owner: Weak<dyn SubscriptionOwner>,
    ) -> Self {
        Self {
            key,
            token,
            owner,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostics: None,
        }
    }

    #[inline]
    pub(crate) const fn key(&self) -> DependencyKey {
        self.key
    }

    #[inline]
    pub(crate) const fn token(&self) -> SubscriptionToken {
        self.token
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn with_graph_diagnostics(mut self, diagnostics: GraphDiagnosticsRecorder) -> Self {
        assert!(
            self.diagnostics.is_none(),
            "one dependency lease cannot belong to two diagnostic captures"
        );
        diagnostics.record_edge_addition();
        self.diagnostics = Some(diagnostics);
        self
    }
}

impl fmt::Debug for DependencyLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DependencyLease")
            .field("key", &self.key)
            .field("token", &self.token)
            .field("owner_alive", &(self.owner.strong_count() != 0))
            .finish()
    }
}

impl Drop for DependencyLease {
    fn drop(&mut self) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        if let Some(diagnostics) = &self.diagnostics {
            diagnostics.record_detach_attempt();
        }
        if let Some(owner) = self.owner.upgrade() {
            owner.detach(self.key, self.token);
        }
    }
}

/// Publisher operations required by a dependency capture.
pub(crate) trait DependencySource: Send + Sync {
    type Output;

    fn dependency_key(&self) -> DependencyKey;

    /// Snapshot through an already-live edge.
    fn snapshot(&self) -> Self::Output;

    /// Install a new edge and return a snapshot in one publisher-defined
    /// linearization window.
    fn subscribe_dependency_and_snapshot(
        &self,
        target: SubscriberTarget,
    ) -> (Self::Output, DependencyLease);
}

/// One exact dependency edge owned directly by a retained framework element.
///
/// Unlike [`DependencySet`], this is not a declarative capture: the element
/// knows it always consumes exactly one source. Rebuilds reuse a stable edge,
/// while source replacement installs the new edge before releasing the old
/// lease so a concurrent write cannot fall through an unsubscribed gap.
pub(crate) struct DirectDependency {
    lease: Option<DependencyLease>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectDependencyIdentity {
    key: DependencyKey,
    token: SubscriptionToken,
}

/// A prepared direct-edge replacement that publishes only on explicit commit.
///
/// Dropping this value rolls back a newly installed edge and leaves the old
/// edge untouched. That lets a view keep the preparation alive across every
/// fallible child build/reconcile step.
#[must_use = "prepared dependency changes roll back unless explicitly committed"]
pub(crate) struct DirectDependencyUpdate {
    expected: DirectDependencyIdentity,
    replacement: Option<DirectDependency>,
}

enum OptionalDirectDependencyReplacement {
    Keep,
    Set(DirectDependency),
    Clear,
}

/// Transaction for an optional direct edge, including add and removal.
#[must_use = "prepared optional dependency changes roll back unless explicitly committed"]
pub(crate) struct OptionalDirectDependencyUpdate {
    expected: Option<DirectDependencyIdentity>,
    replacement: OptionalDirectDependencyReplacement,
}

impl DirectDependency {
    fn identity(&self) -> DirectDependencyIdentity {
        let lease = self
            .lease
            .as_ref()
            .expect("a detached direct dependency has no identity");
        DirectDependencyIdentity {
            key: lease.key(),
            token: lease.token(),
        }
    }

    /// Install the first direct edge and return its atomic initial snapshot.
    pub(crate) fn subscribe<S>(source: &S, target: SubscriberTarget) -> (S::Output, Self)
    where
        S: DependencySource + ?Sized,
    {
        let key = source.dependency_key();
        let (snapshot, lease) = source.subscribe_dependency_and_snapshot(target);
        assert_eq!(
            lease.key(),
            key,
            "a dependency source must return a lease for its own key",
        );
        (snapshot, Self { lease: Some(lease) })
    }

    /// Prepare a read and possible source replacement without publishing it.
    ///
    /// The current edge remains installed until [`DirectDependencyUpdate::commit`].
    /// If later user code, child build, or reconciliation unwinds, dropping the
    /// update releases only the provisional new edge.
    pub(crate) fn prepare_read_or_replace<S>(
        &self,
        source: &S,
        target: SubscriberTarget,
    ) -> (S::Output, DirectDependencyUpdate)
    where
        S: DependencySource + ?Sized,
    {
        let expected = self.identity();
        if expected.key == source.dependency_key() {
            return (
                source.snapshot(),
                DirectDependencyUpdate {
                    expected,
                    replacement: None,
                },
            );
        }

        // Install the provisional edge first. The old lease stays live through
        // the publisher's linearization window and all caller-owned fallible
        // work until the update commits.
        let (snapshot, replacement) = Self::subscribe(source, target);
        (
            snapshot,
            DirectDependencyUpdate {
                expected,
                replacement: Some(replacement),
            },
        )
    }

    /// Prepare the complete state transition for an optional direct edge.
    pub(crate) fn prepare_optional_read<S>(
        current: Option<&Self>,
        source: Option<&S>,
        target: SubscriberTarget,
    ) -> (Option<S::Output>, OptionalDirectDependencyUpdate)
    where
        S: DependencySource + ?Sized,
    {
        let expected = current.map(Self::identity);
        match (current, source) {
            (Some(current), Some(source)) if current.identity().key == source.dependency_key() => (
                Some(source.snapshot()),
                OptionalDirectDependencyUpdate {
                    expected,
                    replacement: OptionalDirectDependencyReplacement::Keep,
                },
            ),
            (_, Some(source)) => {
                let (snapshot, replacement) = Self::subscribe(source, target);
                (
                    Some(snapshot),
                    OptionalDirectDependencyUpdate {
                        expected,
                        replacement: OptionalDirectDependencyReplacement::Set(replacement),
                    },
                )
            }
            (Some(_), None) => (
                None,
                OptionalDirectDependencyUpdate {
                    expected,
                    replacement: OptionalDirectDependencyReplacement::Clear,
                },
            ),
            (None, None) => (
                None,
                OptionalDirectDependencyUpdate {
                    expected,
                    replacement: OptionalDirectDependencyReplacement::Keep,
                },
            ),
        }
    }

    /// Release this exact edge before descendant teardown can run callbacks.
    /// Idempotent so the final element drop and repeated lifecycle cleanup are
    /// both harmless.
    pub(crate) fn detach(&mut self) {
        self.lease.take();
    }
}

impl DirectDependencyUpdate {
    /// Publish the prepared replacement and release the prior exact edge.
    pub(crate) fn commit(mut self, slot: &mut DirectDependency) {
        assert_eq!(
            slot.identity(),
            self.expected,
            "direct dependency slot changed while an update was prepared",
        );
        if let Some(replacement) = self.replacement.take() {
            let previous = std::mem::replace(slot, replacement);
            drop(previous);
        }
    }
}

impl OptionalDirectDependencyUpdate {
    /// Publish the prepared optional add, replacement, or removal.
    pub(crate) fn commit(mut self, slot: &mut Option<DirectDependency>) {
        assert_eq!(
            slot.as_ref().map(DirectDependency::identity),
            self.expected,
            "optional direct dependency slot changed while an update was prepared",
        );
        match std::mem::replace(
            &mut self.replacement,
            OptionalDirectDependencyReplacement::Keep,
        ) {
            OptionalDirectDependencyReplacement::Keep => {}
            OptionalDirectDependencyReplacement::Set(replacement) => {
                let previous = slot.replace(replacement);
                drop(previous);
            }
            OptionalDirectDependencyReplacement::Clear => {
                slot.take();
            }
        }
    }
}

#[derive(Debug)]
struct DependencyEntry {
    lease: DependencyLease,
    seen_in_capture: bool,
}

impl DependencyEntry {
    #[inline]
    fn new(lease: DependencyLease) -> Self {
        Self {
            lease,
            seen_in_capture: false,
        }
    }

    #[inline]
    const fn key(&self) -> DependencyKey {
        self.lease.key()
    }
}

type InlineEntries = SmallVec<[DependencyEntry; INLINE_DEPENDENCIES]>;

/// Committed leases for one reactive scope.
pub(crate) struct DependencySet {
    entries: InlineEntries,
    index: Option<FxHashMap<DependencyKey, usize>>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    diagnostics: Option<GraphDiagnosticsRecorder>,
}

impl Default for DependencySet {
    fn default() -> Self {
        Self {
            entries: InlineEntries::new(),
            index: None,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostics: None,
        }
    }
}

impl fmt::Debug for DependencySet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DependencySet")
            .field("len", &self.len())
            .field("inline", &self.is_inline())
            .finish_non_exhaustive()
    }
}

impl DependencySet {
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn with_graph_diagnostics(diagnostics: GraphDiagnosticsRecorder) -> Self {
        Self {
            diagnostics: Some(diagnostics),
            ..Self::default()
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub(crate) fn is_inline(&self) -> bool {
        !self.entries.spilled() && self.index.is_none()
    }

    pub(crate) fn get(&self, key: DependencyKey) -> Option<&DependencyLease> {
        self.find_index(key)
            .and_then(|index| self.entries.get(index))
            .map(|entry| &entry.lease)
    }

    pub(crate) fn clear(&mut self) {
        self.index = None;
        self.entries = InlineEntries::new();
    }

    fn find_index(&self, key: DependencyKey) -> Option<usize> {
        self.index.as_ref().map_or_else(
            || self.entries.iter().position(|entry| entry.key() == key),
            |index| index.get(&key).copied(),
        )
    }

    fn mark_seen(&mut self, key: DependencyKey) -> bool {
        let Some(index) = self.find_index(key) else {
            return false;
        };
        self.entries[index].seen_in_capture = true;
        true
    }

    fn reset_seen(&mut self) {
        for entry in &mut self.entries {
            entry.seen_in_capture = false;
        }
    }

    fn commit_pending(&mut self, mut pending: PendingDependencies) {
        self.entries.retain(|entry| entry.seen_in_capture);
        for entry in &mut self.entries {
            entry.seen_in_capture = false;
        }
        self.entries.extend(pending.entries.drain(..));
        self.rebuild_index();
    }

    fn rebuild_index(&mut self) {
        let len = self.entries.len();
        let excessive_capacity = len.saturating_mul(2).max(INLINE_DEPENDENCIES + 1);
        if self.entries.capacity() > excessive_capacity {
            self.entries.shrink_to_fit();
        }

        if len <= INLINE_DEPENDENCIES {
            self.index = None;
            self.entries.shrink_to_fit();
            return;
        }

        let index = self.index.get_or_insert_with(FxHashMap::default);
        index.clear();
        if index.capacity() > excessive_capacity {
            index.shrink_to(len);
        }
        index.reserve(len);
        for (entry_index, entry) in self.entries.iter().enumerate() {
            assert!(
                index.insert(entry.key(), entry_index).is_none(),
                "committed dependency keys must be unique"
            );
        }
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn diagnostics(&self) -> Option<&GraphDiagnosticsRecorder> {
        self.diagnostics.as_ref()
    }
}

#[derive(Default)]
struct PendingDependencies {
    entries: InlineEntries,
    index: Option<FxHashMap<DependencyKey, usize>>,
}

impl PendingDependencies {
    fn contains(&self, key: DependencyKey) -> bool {
        self.index.as_ref().map_or_else(
            || self.entries.iter().any(|entry| entry.key() == key),
            |index| index.contains_key(&key),
        )
    }

    fn push(&mut self, entry: DependencyEntry) {
        let key = entry.key();
        assert!(
            !self.contains(key),
            "pending dependency keys must be unique"
        );

        if self.index.is_none() && self.entries.len() == INLINE_DEPENDENCIES {
            let mut index = FxHashMap::default();
            index.reserve(self.entries.len() + 1);
            for (entry_index, existing) in self.entries.iter().enumerate() {
                index.insert(existing.key(), entry_index);
            }
            self.index = Some(index);
        }

        let entry_index = self.entries.len();
        self.entries.push(entry);
        if let Some(index) = &mut self.index {
            assert!(index.insert(key, entry_index).is_none());
        }
    }
}

/// Transactional replacement pass over one committed dependency set.
pub(crate) struct DependencyCapture<'a> {
    committed: &'a mut DependencySet,
    target: SubscriberTarget,
    pending: PendingDependencies,
    finished: bool,
}

impl<'a> DependencyCapture<'a> {
    pub(crate) fn new(committed: &'a mut DependencySet, target: SubscriberTarget) -> Self {
        committed.reset_seen();
        Self {
            committed,
            target,
            pending: PendingDependencies::default(),
            finished: false,
        }
    }

    pub(crate) fn read<S>(&mut self, source: &S) -> S::Output
    where
        S: DependencySource + ?Sized,
    {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        if let Some(diagnostics) = self.committed.diagnostics() {
            diagnostics.record_dependency_read();
        }

        let key = source.dependency_key();
        if self.committed.mark_seen(key) || self.pending.contains(key) {
            return source.snapshot();
        }

        let (snapshot, lease) = source.subscribe_dependency_and_snapshot(self.target.clone());
        assert_eq!(
            lease.key(),
            key,
            "a dependency source must return a lease for its own key"
        );
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        let lease = match self.committed.diagnostics().cloned() {
            Some(diagnostics) => lease.with_graph_diagnostics(diagnostics),
            None => lease,
        };
        self.pending.push(DependencyEntry::new(lease));
        snapshot
    }

    pub(crate) fn commit(mut self) {
        let pending = std::mem::take(&mut self.pending);
        self.committed.commit_pending(pending);
        self.finished = true;
    }
}

impl Drop for DependencyCapture<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.committed.reset_seen();
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        if let Some(diagnostics) = self.committed.diagnostics() {
            diagnostics.record_capture_rollback();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Weak};

    use parking_lot::Mutex;
    use rustc_hash::FxHashMap;

    use super::{
        DependencyCapture, DependencyKey, DependencyLease, DependencySet, DependencySource,
        DirectDependency, SourceId, SubscriberTarget, SubscriptionOwner, SubscriptionToken,
    };
    use crate::alloc_counter::thread_snapshot;
    use crate::component::DirtyKind;
    use crate::interaction::ElementId;
    use crate::reactive::DirtyRegistry;

    #[derive(Default)]
    struct TestOwner {
        routes: Mutex<FxHashMap<SubscriptionToken, (DependencyKey, SubscriberTarget)>>,
        attaches: AtomicUsize,
        detaches: AtomicUsize,
    }

    impl TestOwner {
        fn attach(&self, key: DependencyKey, token: SubscriptionToken, target: SubscriberTarget) {
            assert!(
                self.routes.lock().insert(token, (key, target)).is_none(),
                "subscription tokens must never be recycled"
            );
            self.attaches.fetch_add(1, Ordering::SeqCst);
        }

        fn attach_count(&self) -> usize {
            self.attaches.load(Ordering::SeqCst)
        }

        fn detach_count(&self) -> usize {
            self.detaches.load(Ordering::SeqCst)
        }

        fn live_count(&self) -> usize {
            self.routes.lock().len()
        }
    }

    impl SubscriptionOwner for TestOwner {
        fn detach(&self, key: DependencyKey, token: SubscriptionToken) {
            self.detaches.fetch_add(1, Ordering::SeqCst);
            let removed = self.routes.lock().remove(&token);
            assert_eq!(removed.as_ref().map(|(stored, _)| *stored), Some(key));
        }
    }

    struct TestSource {
        key: DependencyKey,
        value: AtomicUsize,
        owner: Arc<TestOwner>,
    }

    impl TestSource {
        fn new(value: usize) -> Self {
            Self {
                key: DependencyKey::new(SourceId::new()),
                value: AtomicUsize::new(value),
                owner: Arc::new(TestOwner::default()),
            }
        }

        fn key(&self) -> DependencyKey {
            self.key
        }
    }

    impl DependencySource for TestSource {
        type Output = usize;

        fn dependency_key(&self) -> DependencyKey {
            self.key
        }

        fn snapshot(&self) -> Self::Output {
            self.value.load(Ordering::SeqCst)
        }

        fn subscribe_dependency_and_snapshot(
            &self,
            target: SubscriberTarget,
        ) -> (Self::Output, DependencyLease) {
            let token = SubscriptionToken::new();
            self.owner.attach(self.key, token, target);
            let owner: Arc<dyn SubscriptionOwner> = self.owner.clone();
            let weak: Weak<dyn SubscriptionOwner> = Arc::downgrade(&owner);
            let lease = DependencyLease::new(self.key, token, weak);
            (self.snapshot(), lease)
        }
    }

    fn target() -> (Arc<DirtyRegistry>, SubscriberTarget) {
        let registry = Arc::new(DirtyRegistry::new());
        let target = SubscriberTarget::new(
            ElementId::new(),
            Arc::downgrade(&registry),
            DirtyKind::Rebuild,
        );
        (registry, target)
    }

    fn commit(committed: &mut DependencySet, target: &SubscriberTarget, sources: &[&TestSource]) {
        let mut capture = DependencyCapture::new(committed, target.clone());
        for source in sources {
            let _ = capture.read(*source);
        }
        capture.commit();
    }

    #[test]
    fn capture_commit_diffs_conditional_dependencies() {
        let (_registry, target) = target();
        let selector = TestSource::new(0);
        let source_a = TestSource::new(10);
        let source_b = TestSource::new(20);
        let mut committed = DependencySet::default();

        commit(&mut committed, &target, &[&selector, &source_a]);
        let selector_token = committed
            .get(selector.key())
            .expect("selector committed")
            .token();

        commit(&mut committed, &target, &[&selector, &source_b]);

        assert_eq!(committed.len(), 2);
        assert_eq!(
            committed
                .get(selector.key())
                .expect("selector retained")
                .token(),
            selector_token,
            "the common selector edge must retain its token"
        );
        assert_eq!(selector.owner.attach_count(), 1);
        assert_eq!(selector.owner.detach_count(), 0);
        assert_eq!(source_a.owner.attach_count(), 1);
        assert_eq!(source_a.owner.detach_count(), 1);
        assert_eq!(source_b.owner.attach_count(), 1);
        assert_eq!(source_b.owner.detach_count(), 0);
    }

    #[test]
    fn capture_drop_rolls_back_new_edges_and_retains_committed_edges() {
        let (_registry, target) = target();
        let source_a = TestSource::new(10);
        let source_b = TestSource::new(20);
        let mut committed = DependencySet::default();

        commit(&mut committed, &target, &[&source_a]);
        let token_before = committed.get(source_a.key()).expect("A committed").token();
        {
            let mut capture = DependencyCapture::new(&mut committed, target);
            assert_eq!(capture.read(&source_b), 20);
        }

        assert_eq!(committed.len(), 1);
        assert_eq!(
            committed.get(source_a.key()).expect("A retained").token(),
            token_before
        );
        assert_eq!(source_a.owner.live_count(), 1);
        assert_eq!(source_a.owner.detach_count(), 0);
        assert_eq!(source_b.owner.live_count(), 0);
        assert_eq!(source_b.owner.detach_count(), 1);
    }

    #[test]
    fn alternating_one_of_two_dependencies_100k_times_stays_bounded() {
        let (_registry, target) = target();
        let source_a = TestSource::new(10);
        let source_b = TestSource::new(20);
        let mut committed = DependencySet::default();

        // Warm both publisher maps and return to A before measuring.
        commit(&mut committed, &target, &[&source_a]);
        commit(&mut committed, &target, &[&source_b]);
        commit(&mut committed, &target, &[&source_a]);

        let before = thread_snapshot();
        let mut peak_simultaneous = 1_usize;
        for pass in 0..100_000 {
            let source = if pass % 2 == 0 { &source_a } else { &source_b };
            let mut capture = DependencyCapture::new(&mut committed, target.clone());
            let _ = capture.read(source);
            peak_simultaneous =
                peak_simultaneous.max(source_a.owner.live_count() + source_b.owner.live_count());
            capture.commit();
        }
        let allocation_delta = thread_snapshot().delta_since(before);

        assert_eq!(committed.len(), 1);
        assert!(
            committed.is_inline(),
            "one edge must stay in inline storage"
        );
        assert_eq!(peak_simultaneous, 2);
        assert_eq!(source_a.owner.live_count() + source_b.owner.live_count(), 1);
        assert_eq!(
            allocation_delta.allocs, 0,
            "steady passes must not allocate"
        );
        assert_eq!(
            allocation_delta.deallocs, 0,
            "steady passes must not deallocate"
        );
    }

    #[test]
    fn repeated_reads_share_one_subscription_edge() {
        let (_registry, target) = target();
        let source = TestSource::new(42);
        let mut committed = DependencySet::default();

        let mut capture = DependencyCapture::new(&mut committed, target);
        assert_eq!(capture.read(&source), 42);
        assert_eq!(capture.read(&source), 42);
        capture.commit();

        assert_eq!(committed.len(), 1);
        assert_eq!(source.owner.attach_count(), 1);
        assert_eq!(source.owner.detach_count(), 0);
    }

    #[test]
    fn direct_dependency_reuses_a_stable_source_without_edge_churn() {
        let (_registry, target) = target();
        let source = TestSource::new(42);

        let (snapshot, mut dependency) = DirectDependency::subscribe(&source, target.clone());
        assert_eq!(snapshot, 42);
        assert_eq!(source.owner.attach_count(), 1);

        source.value.store(99, Ordering::SeqCst);
        let (snapshot, update) = dependency.prepare_read_or_replace(&source, target);
        assert_eq!(snapshot, 99);
        update.commit(&mut dependency);
        assert_eq!(source.owner.attach_count(), 1);
        assert_eq!(source.owner.detach_count(), 0);
        assert_eq!(source.owner.live_count(), 1);
    }

    #[test]
    fn direct_dependency_installs_replacement_before_dropping_old_edge() {
        struct ReplacementSource<'a> {
            inner: TestSource,
            old_owner: &'a TestOwner,
        }

        impl DependencySource for ReplacementSource<'_> {
            type Output = usize;

            fn dependency_key(&self) -> DependencyKey {
                self.inner.dependency_key()
            }

            fn snapshot(&self) -> Self::Output {
                self.inner.snapshot()
            }

            fn subscribe_dependency_and_snapshot(
                &self,
                target: SubscriberTarget,
            ) -> (Self::Output, DependencyLease) {
                assert_eq!(
                    self.old_owner.live_count(),
                    1,
                    "the old edge must remain installed until the replacement is live",
                );
                self.inner.subscribe_dependency_and_snapshot(target)
            }
        }

        let (_registry, target) = target();
        let old = TestSource::new(1);
        let replacement = ReplacementSource {
            inner: TestSource::new(2),
            old_owner: old.owner.as_ref(),
        };
        let (_, mut dependency) = DirectDependency::subscribe(&old, target.clone());

        let (snapshot, update) = dependency.prepare_read_or_replace(&replacement, target);
        assert_eq!(snapshot, 2);
        assert_eq!(old.owner.live_count(), 1);
        assert_eq!(replacement.inner.owner.live_count(), 1);
        update.commit(&mut dependency);
        assert_eq!(old.owner.live_count(), 0);
        assert_eq!(old.owner.detach_count(), 1);
        assert_eq!(replacement.inner.owner.live_count(), 1);
    }

    #[test]
    fn direct_dependency_detach_is_immediate_and_idempotent() {
        let (_registry, target) = target();
        let source = TestSource::new(1);
        let (_, mut dependency) = DirectDependency::subscribe(&source, target);
        assert_eq!(source.owner.live_count(), 1);

        dependency.detach();
        dependency.detach();

        assert_eq!(source.owner.live_count(), 0);
        assert_eq!(source.owner.detach_count(), 1);
    }

    #[test]
    fn dropping_prepared_replacement_rolls_back_new_and_preserves_old() {
        let (_registry, target) = target();
        let old = TestSource::new(1);
        let replacement = TestSource::new(2);
        let (_, dependency) = DirectDependency::subscribe(&old, target.clone());

        let (snapshot, update) = dependency.prepare_read_or_replace(&replacement, target.clone());
        assert_eq!(snapshot, 2);
        assert_eq!(old.owner.live_count(), 1);
        assert_eq!(replacement.owner.live_count(), 1);
        drop(update);

        assert_eq!(old.owner.live_count(), 1);
        assert_eq!(old.owner.detach_count(), 0);
        assert_eq!(replacement.owner.live_count(), 0);
        assert_eq!(replacement.owner.detach_count(), 1);
    }

    #[test]
    fn dropping_prepared_optional_removal_preserves_old_edge() {
        let (_registry, target) = target();
        let source = TestSource::new(1);
        let (_, dependency) = DirectDependency::subscribe(&source, target.clone());
        let mut slot = Some(dependency);

        let (snapshot, update) =
            DirectDependency::prepare_optional_read::<TestSource>(slot.as_ref(), None, target);
        assert_eq!(snapshot, None);
        drop(update);

        assert_eq!(source.owner.live_count(), 1);
        assert_eq!(source.owner.detach_count(), 0);
        slot.take();
        assert_eq!(source.owner.live_count(), 0);
    }

    #[test]
    fn adaptive_set_returns_to_inline_storage_after_a_large_branch_is_removed() {
        let (_registry, target) = target();
        let sources = (0..12).map(TestSource::new).collect::<Vec<_>>();
        let all_sources = sources.iter().collect::<Vec<_>>();
        let mut committed = DependencySet::default();

        commit(&mut committed, &target, &all_sources);
        assert_eq!(committed.len(), 12);
        assert!(!committed.is_inline());

        commit(&mut committed, &target, &[&sources[0]]);
        assert_eq!(committed.len(), 1);
        assert!(committed.is_inline());
        assert_eq!(sources[0].owner.detach_count(), 0);
        assert!(
            sources[1..]
                .iter()
                .all(|source| source.owner.detach_count() == 1)
        );
    }

    #[test]
    fn identities_and_subscription_tokens_never_collide_across_threads() {
        use std::collections::HashSet;

        let workers = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..4_096)
                        .map(|_| (SourceId::new(), SubscriptionToken::new()))
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        let generated = workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("identity worker"))
            .collect::<Vec<_>>();

        let source_ids = generated
            .iter()
            .map(|(source, _)| *source)
            .collect::<HashSet<_>>();
        let tokens = generated
            .iter()
            .map(|(_, token)| *token)
            .collect::<HashSet<_>>();
        assert_eq!(source_ids.len(), generated.len());
        assert_eq!(tokens.len(), generated.len());
    }

    #[test]
    fn graph_diagnostics_follow_the_associated_set_and_lease_lifetimes() {
        use crate::reactive::diagnostics;

        let graph_diagnostics = diagnostics::capture();
        let mut committed = DependencySet::with_graph_diagnostics(graph_diagnostics.recorder());
        let (_registry, target) = target();
        let source = TestSource::new(7);

        commit(&mut committed, &target, &[&source]);
        assert_eq!(
            graph_diagnostics.snapshot(),
            diagnostics::GraphDiagnosticsSnapshot {
                dependency_reads: 1,
                edge_additions: 1,
                detach_attempts: 0,
                capture_rollbacks: 0,
                scope_factory_runs: 0,
                live_edges: 1,
                peak_live_edges: 1,
                source_census_passes: 0,
                state_key_removal_visits: 0,
            }
        );

        {
            let mut capture = DependencyCapture::new(&mut committed, target);
            assert_eq!(capture.read(&source), 7);
        }
        let rolled_back = graph_diagnostics.snapshot();
        assert_eq!(rolled_back.dependency_reads, 2);
        assert_eq!(rolled_back.edge_additions, 1);
        assert_eq!(rolled_back.detach_attempts, 0);
        assert_eq!(rolled_back.capture_rollbacks, 1);
        assert_eq!(rolled_back.live_edges, 1);
        assert_eq!(rolled_back.peak_live_edges, 1);

        drop(committed);
        let after_teardown = graph_diagnostics.snapshot();
        assert_eq!(after_teardown.detach_attempts, 1);
        assert_eq!(after_teardown.live_edges, 0);
        assert_eq!(after_teardown.peak_live_edges, 1);
    }
}

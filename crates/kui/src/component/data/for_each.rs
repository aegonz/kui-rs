//! Keyed iteration for efficient list rendering.

use std::hash::Hash;
use std::marker::PhantomData;

use crate::component::context::BuildContext;
use crate::component::traits::{AnyView, RebuildOutcome, View};

use super::identifiable::Identifiable;
use super::keyed_list::{KeyedListElement, hash_key};

/// Build a keyed [`ForEach`] over items that implement [`Identifiable`].
///
/// This is the ergonomic entry point for keyed list rendering when the item
/// type carries its own stable identity. It is equivalent to
/// `ForEach::new(items, |item| item.id(), view_fn)`.
///
/// ```ignore
/// use kui::component::data::{Identifiable, for_each_identified};
///
/// #[derive(Clone)]
/// struct Order { id: u64, symbol: String }
/// impl Identifiable for Order {
///     type Id = u64;
///     fn id(&self) -> u64 { self.id }
/// }
///
/// VStack::new((
///     for_each_identified(orders, |order| OrderRow::new(order)),
/// ))
/// ```
#[inline]
#[allow(clippy::type_complexity)]
pub fn for_each_identified<I, T, V, VF>(
    items: I,
    view_fn: VF,
) -> ForEach<I, T, T::Id, V, fn(&T) -> T::Id, VF>
where
    I: IntoIterator<Item = T> + Clone + Send + 'static,
    T: Identifiable + Send + 'static,
    T::Id: Hash + Eq + Send + 'static,
    V: View,
    VF: Fn(&T) -> V + Send + 'static,
{
    ForEach::new(items, T::id as fn(&T) -> T::Id, view_fn)
}

/// Keyed iteration over a collection for efficient list rendering.
///
/// `ForEach` renders a view for each item in a collection, using keys to
/// track items across updates. When items are added, removed, or reordered,
/// only the affected elements are updated.
///
/// # Type Parameters
///
/// * `I` - The collection type (anything that can be iterated)
/// * `T` - The item type
/// * `K` - The key type (must be hashable)
/// * `V` - The view type produced for each item
/// * `KF` - The key extraction function
/// * `VF` - The view creation function
///
/// # Key Hashing
///
/// Keys are hashed to `u64` for storage efficiency. While hash collisions
/// are extremely rare with a good hash function (probability of ~1 in 2^64
/// for random keys), they could theoretically cause incorrect element reuse.
/// For collision-sensitive use cases, ensure keys are unique within the
/// collection.
///
/// Future versions may add collision detection if needed.
///
/// # Stateful Lists — When NOT to Use Tuples
///
/// Use `ForEach` instead of tuple children when list items can be inserted,
/// removed, or reordered. Tuple children are reconciled positionally:
/// element `i` of the new tuple reuses the retained element at position `i`
/// from the previous tuple. For lists with stateful items (text fields,
/// scroll views, in-flight animations) that pairing is wrong as soon as
/// the order changes.
///
/// ## Bug — tuple positional reuse
///
/// ```ignore
/// // Frame N — three rows, each with its own focus / scroll / animation state.
/// VStack::new((
///     RowView::new(items[0]),  // Alice
///     RowView::new(items[1]),  // Bob (focused, scrolled to char 12)
///     RowView::new(items[2]),  // Carol
/// ))
///
/// // Frame N+1 — Bob was removed.
/// VStack::new((
///     RowView::new(items[0]),  // Alice  ← reuses index 0 (Alice)
///     RowView::new(items[2]),  // Carol  ← reuses index 1 (Bob's element!)
/// ))
/// ```
///
/// Carol now renders into Bob's retained element. Bob's caret position,
/// scroll offset, animation progress, and focus all bleed into Carol.
/// The bug is silent — there is no panic or warning.
///
/// ## Fix — `ForEach` keys retained elements by item identity
///
/// ```ignore
/// VStack::new((
///     ForEach::new(items, |item| item.id, |item| RowView::new(item)),
/// ))
/// ```
///
/// `ForEach` looks each item up by its key, finds the retained element that
/// was paired with that key on the previous frame, and reuses it. Inserting,
/// removing, or reordering items moves the retained elements with them.
///
/// **Rule of thumb:** any list whose contents can change between frames —
/// even if it's only two or three items — should use `ForEach` with a stable
/// key, never a tuple.
///
/// # Example
///
/// ```ignore
/// let items = vec![
///     Item { id: 1, name: "Alice" },
///     Item { id: 2, name: "Bob" },
/// ];
///
/// ForEach::new(
///     items,
///     |item| item.id,           // Key function
///     |item| ItemRow::new(item), // View function
/// )
/// ```
pub struct ForEach<I, T, K, V, KF, VF>
where
    I: IntoIterator<Item = T>,
    K: Hash + Eq,
    V: View,
    KF: Fn(&T) -> K,
    VF: Fn(&T) -> V,
{
    items: I,
    key_fn: KF,
    view_fn: VF,
    _phantom: PhantomData<(T, K, V)>,
}

impl<I, T, K, V, KF, VF> ForEach<I, T, K, V, KF, VF>
where
    I: IntoIterator<Item = T>,
    K: Hash + Eq,
    V: View,
    KF: Fn(&T) -> K,
    VF: Fn(&T) -> V,
{
    /// Create a new ForEach view.
    ///
    /// # Arguments
    ///
    /// * `items` - The collection to iterate over
    /// * `key_fn` - Function to extract a unique key from each item
    /// * `view_fn` - Function to create a view for each item
    #[inline]
    pub fn new(items: I, key_fn: KF, view_fn: VF) -> Self {
        Self {
            items,
            key_fn,
            view_fn,
            _phantom: PhantomData,
        }
    }
}

impl<I, T, K, V, KF, VF> View for ForEach<I, T, K, V, KF, VF>
where
    I: IntoIterator<Item = T> + Clone + Send + 'static,
    T: Send + 'static,
    K: Hash + Eq + Send + 'static,
    V: View,
    KF: Fn(&T) -> K + Send + 'static,
    VF: Fn(&T) -> V + Send + 'static,
{
    type Element = ForEachElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let views = self.items.clone().into_iter().map(|item| {
            let key = (self.key_fn)(&item);
            let key_hash = hash_key(&key);
            let view = (self.view_fn)(&item);
            (key_hash, Box::new(view) as Box<dyn AnyView>)
        });

        ForEachElement::from_views(views, ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Phase 3 override (ADR-021): forward the keyed-list reconciler's
    /// [`RebuildOutcome`] — `ContentChanged` when the keyed set is
    /// stable and at least one child reported a content rebuild,
    /// `StructureChanged` when the keyed set changed (or reordered).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let new_items: Vec<_> = self.items.clone().into_iter().collect();
        let views = new_items.iter().map(|item| {
            let key = (self.key_fn)(item);
            let key_hash = hash_key(&key);
            let view = (self.view_fn)(item);
            (key_hash, Box::new(view) as Box<dyn AnyView>)
        });

        element.reconcile_views(views, ctx)
    }
}

/// Element backing for [`ForEach`].
pub type ForEachElement = KeyedListElement;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::LayoutCtx;
    use crate::component::dirty::DirtyFlags;
    use crate::component::primitives::RectView;
    use crate::component::traits::{Element, Lifecycle};
    use crate::environment::Environment;
    use crate::interaction::ElementId;
    use crate::layout::{BoxConstraints, LayoutOwner, Rect, Size};
    use crate::lifecycle::{LifecycleContext, MountContext};
    use crate::reconciler::Reconciler;
    use crate::render::RenderContext;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Create a test mount context (doesn't require a full runtime).
    fn test_mount_context() -> MountContext {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let h = crate::test_redraw::test_redraw_harness();
        let _rx = h.rx;
        MountContext::new(runtime.handle().clone(), h.scheduler)
    }

    #[derive(Clone)]
    #[allow(dead_code)]
    struct Item {
        id: u32,
        value: String,
    }

    #[test]
    fn test_for_each_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![
            Item {
                id: 1,
                value: "a".into(),
            },
            Item {
                id: 2,
                value: "b".into(),
            },
            Item {
                id: 3,
                value: "c".into(),
            },
        ];

        let view = ForEach::new(items, |item| item.id, |_item| RectView::new());
        let element = view.build(&mut ctx);

        assert_eq!(element.len(), 3);
    }

    #[test]
    fn test_for_each_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items: Vec<Item> = vec![];

        let view = ForEach::new(items, |item| item.id, |_item| RectView::new());
        let element = view.build(&mut ctx);

        assert!(element.is_empty());
    }

    #[test]
    fn test_for_each_rebuild_same_items() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items1 = vec![
            Item {
                id: 1,
                value: "a".into(),
            },
            Item {
                id: 2,
                value: "b".into(),
            },
        ];

        let view1 = ForEach::new(items1, |item| item.id, |_item| RectView::new());
        let mut element = view1.build(&mut ctx);

        let items2 = vec![
            Item {
                id: 1,
                value: "a".into(),
            },
            Item {
                id: 2,
                value: "b".into(),
            },
        ];

        let view2 = ForEach::new(items2, |item| item.id, |_item| RectView::new());
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(!changed);
        assert_eq!(element.len(), 2);
    }

    #[test]
    fn test_for_each_rebuild_added_item() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items1 = vec![Item {
            id: 1,
            value: "a".into(),
        }];

        let view1 = ForEach::new(items1, |item| item.id, |_item| RectView::new());
        let mut element = view1.build(&mut ctx);

        let items2 = vec![
            Item {
                id: 1,
                value: "a".into(),
            },
            Item {
                id: 2,
                value: "b".into(),
            },
        ];

        let view2 = ForEach::new(items2, |item| item.id, |_item| RectView::new());
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.len(), 2);
    }

    #[test]
    fn test_for_each_rebuild_removed_item() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items1 = vec![
            Item {
                id: 1,
                value: "a".into(),
            },
            Item {
                id: 2,
                value: "b".into(),
            },
        ];

        let view1 = ForEach::new(items1, |item| item.id, |_item| RectView::new());
        let mut element = view1.build(&mut ctx);

        let items2 = vec![Item {
            id: 1,
            value: "a".into(),
        }];

        let view2 = ForEach::new(items2, |item| item.id, |_item| RectView::new());
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.len(), 1);
    }

    #[test]
    fn test_for_each_rebuild_reordered() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items1 = vec![
            Item {
                id: 1,
                value: "a".into(),
            },
            Item {
                id: 2,
                value: "b".into(),
            },
        ];

        let view1 = ForEach::new(items1, |item| item.id, |_item| RectView::new());
        let mut element = view1.build(&mut ctx);

        let items2 = vec![
            Item {
                id: 2,
                value: "b".into(),
            },
            Item {
                id: 1,
                value: "a".into(),
            },
        ];

        let view2 = ForEach::new(items2, |item| item.id, |_item| RectView::new());
        let changed = view2.rebuild(&mut element, &mut ctx);

        // Order changed
        assert!(changed);
        assert_eq!(element.len(), 2);
    }

    // Tracked view for lifecycle testing
    struct TrackedView {
        mount_count: Arc<AtomicU32>,
        unmount_count: Arc<AtomicU32>,
    }

    struct TrackedElement {
        mount_count: Arc<AtomicU32>,
        unmount_count: Arc<AtomicU32>,
    }

    impl View for TrackedView {
        type Element = TrackedElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            TrackedElement {
                mount_count: self.mount_count.clone(),
                unmount_count: self.unmount_count.clone(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for TrackedElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
            Some(self)
        }

        fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
            Some(self)
        }

        fn element_id(&self) -> ElementId {
            ElementId::default()
        }
    }
    impl Lifecycle for TrackedElement {
        fn on_mount(&mut self, _ctx: &mut MountContext) {
            self.mount_count.fetch_add(1, Ordering::SeqCst);
        }

        fn on_unmount(&mut self, _ctx: &LifecycleContext) {
            self.unmount_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn test_for_each_lifecycle_mount() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let mount_count = Arc::new(AtomicU32::new(0));
        let unmount_count = Arc::new(AtomicU32::new(0));

        let items = vec![1, 2, 3];
        let mc = mount_count.clone();
        let uc = unmount_count.clone();

        let view = ForEach::new(
            items,
            |&id| id,
            move |_| TrackedView {
                mount_count: mc.clone(),
                unmount_count: uc.clone(),
            },
        );
        let mut element = view.build(&mut ctx);
        // Use Reconciler::mount_tree to properly traverse children
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        assert_eq!(mount_count.load(Ordering::SeqCst), 3);
        assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_for_each_lifecycle_unmount_removed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let mount_count = Arc::new(AtomicU32::new(0));
        let unmount_count = Arc::new(AtomicU32::new(0));

        let items1 = vec![1, 2, 3];
        let mc = mount_count.clone();
        let uc = unmount_count.clone();

        let view1 = ForEach::new(
            items1,
            |&id| id,
            move |_| TrackedView {
                mount_count: mc.clone(),
                unmount_count: uc.clone(),
            },
        );
        let mut element = view1.build(&mut ctx);
        // Use Reconciler::mount_tree to properly traverse children
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        assert_eq!(mount_count.load(Ordering::SeqCst), 3);

        // Remove item 2
        let items2 = vec![1, 3];
        let mc = mount_count.clone();
        let uc = unmount_count.clone();

        let view2 = ForEach::new(
            items2,
            |&id| id,
            move |_| TrackedView {
                mount_count: mc.clone(),
                unmount_count: uc.clone(),
            },
        );
        view2.rebuild(&mut element, &mut ctx);

        assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_for_each_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let items = vec![1, 2, 3];

        let view = ForEach::new(items, |&id| id, |_| RectView::new().size(100.0, 30.0));
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // 3 items × 30px height each = 90px total height
        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 90.0);
    }

    #[test]
    fn test_for_each_unmount_all() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let mount_count = Arc::new(AtomicU32::new(0));
        let unmount_count = Arc::new(AtomicU32::new(0));

        let items = vec![1, 2];
        let mc = mount_count.clone();
        let uc = unmount_count.clone();

        let view = ForEach::new(
            items,
            |&id| id,
            move |_| TrackedView {
                mount_count: mc.clone(),
                unmount_count: uc.clone(),
            },
        );
        let mut element = view.build(&mut ctx);
        let mut mount_ctx = test_mount_context();
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Use Reconciler::unmount_tree to properly traverse children
        let runtime = mount_ctx.runtime_context().clone();
        Reconciler::unmount_tree(&mut element, &runtime);

        assert_eq!(unmount_count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_hash_key() {
        let hash1 = hash_key(&1_u32);
        let hash2 = hash_key(&1_u32);
        let hash3 = hash_key(&2_u32);

        assert_eq!(hash1, hash2);
        assert_ne!(hash1, hash3);
    }

    #[test]
    fn test_hash_key_string() {
        let hash1 = hash_key(&"hello".to_string());
        let hash2 = hash_key(&"hello".to_string());
        let hash3 = hash_key(&"world".to_string());

        assert_eq!(hash1, hash2);
        assert_ne!(hash1, hash3);
    }

    #[test]
    fn test_for_each_children_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![1, 2, 3];
        let view = ForEach::new(items, |&id| id, |_| RectView::new().size(100.0, 30.0));
        let element = view.build(&mut ctx);

        // children() should expose actual child elements for traversal
        assert_eq!(Element::children(&element).len(), 3);
    }

    #[test]
    fn test_for_each_children_mut_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![1, 2];
        let view = ForEach::new(items, |&id| id, |_| RectView::new().size(100.0, 30.0));
        let mut element = view.build(&mut ctx);

        // children_mut() should expose actual child elements for mutable traversal
        assert_eq!(Element::children_mut(&mut element).len(), 2);
    }

    #[test]
    fn test_for_each_cached_child_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let items = vec![1, 2, 3];
        let view = ForEach::new(items, |&id| id, |_| RectView::new().size(100.0, 30.0));
        let mut element = view.build(&mut build_ctx);

        // Before layout, cached bounds are all zero
        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds.len(), 3);
        assert_eq!(bounds[0], Rect::ZERO);

        // layout-v2: single-pass layout positions children; read the LOCAL
        // bounds via cached_child_bounds afterwards (the separate
        // layout_children pass no longer exists).
        let _size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // cached_child_bounds should have valid LOCAL bounds (relative to container)
        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds.len(), 3);
        // First child at LOCAL (0, 0) with size (100, 30)
        assert_eq!(bounds[0].origin.x, 0.0);
        assert_eq!(bounds[0].origin.y, 0.0);
        assert_eq!(bounds[0].size.width, 100.0);
        assert_eq!(bounds[0].size.height, 30.0);
        // Second child at LOCAL (0, 30) - offset by height of first
        assert_eq!(bounds[1].origin.y, 30.0);
    }

    #[test]
    fn test_for_each_dirty_skip_with_reconcile_any() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // Use a tracking view to count rebuilds
        let rebuild_count = Arc::new(AtomicU32::new(0));

        let items = vec![1];
        let rc = rebuild_count.clone();
        let view = ForEach::new(
            items.clone(),
            |&id| id,
            move |_| RebuildTrackingView {
                rebuild_count: rc.clone(),
            },
        );
        let mut element = view.build(&mut ctx);

        // Clear rebuild flags to simulate clean element
        for child in Element::children_mut(&mut element) {
            if let Some(flags) = child.as_mut().dirty_flags_mut() {
                flags.clear_rebuild();
            }
        }
        if let Some(flags) = Element::dirty_flags_mut(&mut element) {
            flags.clear_rebuild();
        }

        // Rebuild with same items - children should be skipped if clean
        let rc = rebuild_count.clone();
        let view2 = ForEach::new(
            items,
            |&id| id,
            move |_| RebuildTrackingView {
                rebuild_count: rc.clone(),
            },
        );
        let _changed = view2.rebuild(&mut element, &mut ctx);

        // The rebuild was skipped because children were clean
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 0);
    }

    /// A view that tracks rebuild calls.
    struct RebuildTrackingView {
        rebuild_count: Arc<AtomicU32>,
    }

    struct RebuildTrackingElement {
        rebuild_count: Arc<AtomicU32>,
        dirty: DirtyFlags,
        id: ElementId,
    }

    impl View for RebuildTrackingView {
        type Element = RebuildTrackingElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            RebuildTrackingElement {
                rebuild_count: self.rebuild_count.clone(),
                dirty: DirtyFlags::needs_rebuild(),
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            element.rebuild_count.fetch_add(1, Ordering::SeqCst);
            false
        }
    }

    impl Element for RebuildTrackingElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn dirty_flags(&self) -> DirtyFlags {
            self.dirty
        }

        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.dirty)
        }

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    #[test]
    fn test_for_each_clears_dirty_flag_after_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![1, 2];
        let view = ForEach::new(
            items.clone(),
            |&id| id,
            |_| RectView::new().size(100.0, 30.0),
        );
        let mut element = view.build(&mut ctx);

        // After build, element should be dirty
        assert!(Element::dirty_flags(&element).needs_rebuild);

        // After rebuild, dirty flag should be cleared
        let view2 = ForEach::new(items, |&id| id, |_| RectView::new().size(100.0, 30.0));
        view2.rebuild(&mut element, &mut ctx);

        // Now element should be clean
        assert!(
            !Element::dirty_flags(&element).needs_rebuild,
            "ForEach should clear its dirty flag after rebuild"
        );
    }

    #[test]
    fn test_for_each_any_dirty_returns_false_after_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![1];
        let view = ForEach::new(
            items.clone(),
            |&id| id,
            |_| RectView::new().size(100.0, 30.0),
        );
        let mut element = view.build(&mut ctx);

        // After build, any_dirty should be true
        assert!(Element::any_dirty(&element));

        // Rebuild to clear flags
        let view2 = ForEach::new(items, |&id| id, |_| RectView::new().size(100.0, 30.0));
        view2.rebuild(&mut element, &mut ctx);

        // Now any_dirty should return false (wrapper and children are clean)
        assert!(
            !Element::any_dirty(&element),
            "any_dirty should return false after rebuild clears all flags"
        );
    }

    #[test]
    fn test_for_each_preserves_bounds_on_rebuild_same_items() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let items = vec![1, 2, 3];
        let view = ForEach::new(
            items.clone(),
            |&id| id,
            |_| RectView::new().size(100.0, 30.0),
        );
        let mut element = view.build(&mut build_ctx);

        // layout-v2: single-pass layout populates LOCAL child bounds.
        let _size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // Verify bounds are set correctly - now LOCAL bounds (relative to container)
        let bounds_before = Element::cached_child_bounds(&element).to_vec();
        assert_eq!(bounds_before.len(), 3);
        assert_eq!(bounds_before[0].origin.x, 0.0);
        assert_eq!(bounds_before[0].origin.y, 0.0);
        assert_eq!(bounds_before[1].origin.y, 30.0);
        assert_eq!(bounds_before[2].origin.y, 60.0);

        // Rebuild with same items (simulates mouse leave scenario)
        let view2 = ForEach::new(items, |&id| id, |_| RectView::new().size(100.0, 30.0));
        let changed = view2.rebuild(&mut element, &mut build_ctx);

        // Should report no change since items are identical
        assert!(!changed);

        // CRITICAL: Bounds should be preserved, not reset to ZERO
        let bounds_after = Element::cached_child_bounds(&element);
        assert_eq!(bounds_after.len(), 3);
        assert_eq!(
            bounds_after[0], bounds_before[0],
            "First child bounds should be preserved after rebuild"
        );
        assert_eq!(
            bounds_after[1], bounds_before[1],
            "Second child bounds should be preserved after rebuild"
        );
        assert_eq!(
            bounds_after[2], bounds_before[2],
            "Third child bounds should be preserved after rebuild"
        );
    }

    /// Element that holds a counter incremented on every layout pass.
    /// Used to prove keyed reconciliation preserves child state across
    /// reorders, since recreating the element resets the counter.
    #[derive(Clone)]
    struct StatefulItem {
        id: u64,
    }

    impl Identifiable for StatefulItem {
        type Id = u64;
        fn id(&self) -> u64 {
            self.id
        }
    }

    struct StatefulView {
        id: u64,
    }

    struct StatefulElement {
        id: u64,
        layout_count: u32,
        dirty: DirtyFlags,
        eid: ElementId,
    }

    impl View for StatefulView {
        type Element = StatefulElement;
        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            StatefulElement {
                id: self.id,
                layout_count: 0,
                dirty: DirtyFlags::needs_rebuild(),
                eid: ElementId::new(),
            }
        }
        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            let changed = element.id != self.id;
            element.id = self.id;
            element.dirty.clear_rebuild();
            changed
        }
    }

    impl Element for StatefulElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            self.layout_count += 1;
            Size::new(10.0, 10.0)
        }
        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
        fn dirty_flags(&self) -> DirtyFlags {
            self.dirty
        }
        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.dirty)
        }
        fn element_id(&self) -> ElementId {
            self.eid
        }
    }

    #[test]
    fn keyed_reorder_preserves_child_state() {
        // Pin: keyed reconciliation preserves per-child INSTANCE identity
        // across reorders. Each `StatefulElement` carries a unique `eid`
        // minted at build; a reused instance keeps its `eid`, a
        // rebuilt-from-scratch element gets a fresh one. Tracking `eid`
        // (rather than a re-layout side effect) proves keyed reuse
        // independently of the per-element layout memo — the memo correctly
        // skips re-measuring a clean reordered child whose size is unchanged.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let items = vec![StatefulItem { id: 1 }, StatefulItem { id: 2 }];
        let view = for_each_identified(items, |item| StatefulView { id: item.id });
        let mut element = view.build(&mut build_ctx);

        let _ = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        // Capture pre-reorder (id -> eid). Children are in id order [1, 2].
        let stateful = |node: &crate::component::ElementNode| {
            let e = node
                .as_element()
                .as_any()
                .downcast_ref::<StatefulElement>()
                .expect("child is StatefulElement");
            (e.id, e.eid)
        };
        let children = Element::children(&element);
        assert_eq!(children.len(), 2);
        let (id0, eid_for_id1) = stateful(&children[0]);
        let (id1, eid_for_id2) = stateful(&children[1]);
        assert_eq!((id0, id1), (1, 2));

        // Reverse order: [2, 1].
        let items2 = vec![StatefulItem { id: 2 }, StatefulItem { id: 1 }];
        let view2 = for_each_identified(items2, |item| StatefulView { id: item.id });
        let _ = view2.rebuild(&mut element, &mut build_ctx);

        let _ = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        // Verify: position 0 now holds the SAME instance (eid) that was at
        // position 1 before (id=2), proving keyed reuse, not positional
        // rebuild. A fresh build would carry a different eid.
        let children = Element::children(&element);
        let (first_item_id, first_element_id) = stateful(&children[0]);
        assert_eq!(first_item_id, 2, "first slot now renders item id=2");
        assert_eq!(
            first_element_id, eid_for_id2,
            "id=2's element instance (eid) survived the reorder — keyed reuse, not rebuild"
        );

        let (second_item_id, second_element_id) = stateful(&children[1]);
        assert_eq!(second_item_id, 1);
        assert_eq!(
            second_element_id, eid_for_id1,
            "id=1's instance survived too — keyed reuse worked for both"
        );
    }

    #[test]
    fn for_each_identified_uses_item_id_as_key() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![StatefulItem { id: 10 }, StatefulItem { id: 20 }];
        let view = for_each_identified(items, |item| StatefulView { id: item.id });
        let element = view.build(&mut ctx);

        assert_eq!(element.len(), 2);
    }

    #[test]
    fn test_for_each_resets_bounds_for_new_items() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let items = vec![1, 2];
        let view = ForEach::new(items, |&id| id, |_| RectView::new().size(100.0, 30.0));
        let mut element = view.build(&mut build_ctx);

        // layout-v2: single-pass layout populates LOCAL child bounds.
        let _size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // Add a new item
        let items2 = vec![1, 2, 3];
        let view2 = ForEach::new(items2, |&id| id, |_| RectView::new().size(100.0, 30.0));
        let changed = view2.rebuild(&mut element, &mut build_ctx);

        // Should report change since new item was added
        assert!(changed);

        // Old items should preserve LOCAL bounds, new item should have ZERO bounds
        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds.len(), 3);
        // Items 1 and 2 should preserve their LOCAL bounds
        assert_eq!(bounds[0].origin.x, 0.0);
        assert_eq!(bounds[0].origin.y, 0.0);
        assert_eq!(bounds[1].origin.y, 30.0);
        // New item 3 should have ZERO bounds until layout
        assert_eq!(bounds[2], Rect::ZERO);
    }
}

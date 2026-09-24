//! Dynamic keyed iteration for heterogeneous view types.
//!
//! Similar to [`ForEach`](super::ForEach), but allows the view factory to return
//! `Box<dyn AnyView>` for heterogeneous child types.

use std::hash::Hash;

use crate::component::context::BuildContext;
use crate::component::traits::{AnyView, RebuildOutcome, View};

use super::keyed_list::{KeyedListElement, hash_key};

/// Dynamic keyed iteration that produces heterogeneous view types.
///
/// Unlike [`ForEach`](super::ForEach) which requires a single concrete View
/// type, `DynForEach` lets the factory return `Box<dyn AnyView>`, enabling
/// different view types for different items.
///
/// `DynForEach` mirrors `ForEach`'s generic surface: any
/// `IntoIterator<Item = T> + Clone` collection (Vec, slice, range, etc.) is
/// accepted, and the key function is a generic `Fn(&T) -> K` so capturing
/// closures work. The single intentional difference is the view-factory
/// return type — pick `ForEach` when every item produces the same view
/// type, and `DynForEach` when the type can vary at runtime.
///
/// # Use Cases
///
/// - Widget grids where each widget can be a different type
/// - Mixed content lists
/// - Plugin systems where view types are determined at runtime
///
/// # Example
///
/// ```ignore
/// DynForEach::new(
///     widget_descriptors,
///     |desc| desc.id,
///     |desc| registry.create(desc.widget_type, desc.config),
/// )
/// ```
pub struct DynForEach<I, T, K, KF, F>
where
    I: IntoIterator<Item = T> + Clone + Send + 'static,
    T: Send + 'static,
    K: Hash + Eq + Send + 'static,
    KF: Fn(&T) -> K + Send + 'static,
    F: Fn(&T) -> Box<dyn AnyView> + Send + 'static,
{
    items: I,
    key_fn: KF,
    view_fn: F,
}

impl<I, T, K, KF, F> DynForEach<I, T, K, KF, F>
where
    I: IntoIterator<Item = T> + Clone + Send + 'static,
    T: Send + 'static,
    K: Hash + Eq + Send + 'static,
    KF: Fn(&T) -> K + Send + 'static,
    F: Fn(&T) -> Box<dyn AnyView> + Send + 'static,
{
    /// Create a new DynForEach view.
    ///
    /// # Arguments
    ///
    /// * `items` - The collection to iterate over (any `IntoIterator + Clone`)
    /// * `key_fn` - Function to extract a unique key from each item
    /// * `view_fn` - Function to create a view for each item (returns `Box<dyn AnyView>`)
    #[inline]
    pub fn new(items: I, key_fn: KF, view_fn: F) -> Self {
        Self {
            items,
            key_fn,
            view_fn,
        }
    }
}

impl<I, T, K, KF, F> View for DynForEach<I, T, K, KF, F>
where
    I: IntoIterator<Item = T> + Clone + Send + 'static,
    T: Send + 'static,
    K: Hash + Eq + Send + 'static,
    KF: Fn(&T) -> K + Send + 'static,
    F: Fn(&T) -> Box<dyn AnyView> + Send + 'static,
{
    type Element = DynForEachElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let views = self.items.clone().into_iter().map(|item| {
            let key = (self.key_fn)(&item);
            let key_hash = hash_key(&key);
            let view = (self.view_fn)(&item);
            (key_hash, view)
        });

        DynForEachElement::from_views(views, ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Phase 3 override (ADR-021): mirrors `ForEach::rebuild_outcome`.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let views = self.items.clone().into_iter().map(|item| {
            let key = (self.key_fn)(&item);
            let key_hash = hash_key(&key);
            let view = (self.view_fn)(&item);
            (key_hash, view)
        });

        element.reconcile_views(views, ctx)
    }
}

/// Element backing for [`DynForEach`].
pub type DynForEachElement = KeyedListElement;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::Empty;
    use crate::component::LayoutCtx;
    use crate::component::primitives::RectView;
    use crate::component::traits::{Element, Lifecycle};
    use crate::environment::Environment;
    use crate::interaction::ElementId;
    use crate::layout::{BoxConstraints, LayoutOwner, Size};
    use crate::lifecycle::{LifecycleContext, MountContext};
    use crate::reconciler::Reconciler;
    use crate::render::RenderContext;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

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
    struct Item {
        id: u32,
        widget_type: &'static str,
    }

    #[test]
    fn test_dyn_for_each_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![
            Item {
                id: 1,
                widget_type: "clock",
            },
            Item {
                id: 2,
                widget_type: "chart",
            },
            Item {
                id: 3,
                widget_type: "empty",
            },
        ];

        let view = DynForEach::new(
            items,
            |item| item.id,
            |_item| Box::new(Empty) as Box<dyn AnyView>,
        );
        let element = view.build(&mut ctx);

        assert_eq!(element.len(), 3);
    }

    #[test]
    fn test_dyn_for_each_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items: Vec<Item> = vec![];

        let view = DynForEach::new(
            items,
            |item| item.id,
            |_item| Box::new(Empty) as Box<dyn AnyView>,
        );
        let element = view.build(&mut ctx);

        assert!(element.is_empty());
    }

    #[test]
    fn test_dyn_for_each_heterogeneous_views() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![
            Item {
                id: 1,
                widget_type: "rect",
            },
            Item {
                id: 2,
                widget_type: "empty",
            },
        ];

        // Factory returns different view types based on widget_type
        let view = DynForEach::new(
            items,
            |item| item.id,
            |item| -> Box<dyn AnyView> {
                match item.widget_type {
                    "rect" => Box::new(RectView::new().size(100.0, 50.0)),
                    _ => Box::new(Empty),
                }
            },
        );

        let element = view.build(&mut ctx);
        assert_eq!(element.len(), 2);
    }

    #[test]
    fn dyn_for_each_accepts_array_collection() {
        // Mirrors ForEach's iterator generality. Before P1.4, DynForEach
        // required Vec<T>; arrays/slices and ranges should now work too.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = DynForEach::new(
            [10_u32, 20, 30],
            |item| *item,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );
        let element = view.build(&mut ctx);

        assert_eq!(element.len(), 3);
        assert!(element.contains_key_hash(hash_key(&10_u32)));
        assert!(element.contains_key_hash(hash_key(&20_u32)));
        assert!(element.contains_key_hash(hash_key(&30_u32)));
    }

    #[test]
    fn dyn_for_each_accepts_range_collection() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = DynForEach::new(
            0_u32..4,
            |item| *item,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );
        let element = view.build(&mut ctx);

        assert_eq!(element.len(), 4);
    }

    #[test]
    fn test_dyn_for_each_key_function_accepts_capturing_closure() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let key_offset = 100;

        let view = DynForEach::new(
            vec![1, 2, 3],
            move |item| *item + key_offset,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );

        let element = view.build(&mut ctx);

        assert_eq!(element.len(), 3);
        assert!(element.contains_key_hash(hash_key(&101)));
        assert!(element.contains_key_hash(hash_key(&102)));
        assert!(element.contains_key_hash(hash_key(&103)));
    }

    #[test]
    fn test_dyn_for_each_rebuild_same_items() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![
            Item {
                id: 1,
                widget_type: "a",
            },
            Item {
                id: 2,
                widget_type: "b",
            },
        ];

        let view1 = DynForEach::new(
            items.clone(),
            |item| item.id,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );
        let mut element = view1.build(&mut ctx);

        let view2 = DynForEach::new(
            items,
            |item| item.id,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(!changed);
        assert_eq!(element.len(), 2);
    }

    #[test]
    fn test_dyn_for_each_rebuild_added_item() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items1 = vec![Item {
            id: 1,
            widget_type: "a",
        }];

        let view1 = DynForEach::new(
            items1,
            |item| item.id,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );
        let mut element = view1.build(&mut ctx);

        let items2 = vec![
            Item {
                id: 1,
                widget_type: "a",
            },
            Item {
                id: 2,
                widget_type: "b",
            },
        ];

        let view2 = DynForEach::new(
            items2,
            |item| item.id,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.len(), 2);
    }

    #[test]
    fn test_dyn_for_each_rebuild_removed_item() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items1 = vec![
            Item {
                id: 1,
                widget_type: "a",
            },
            Item {
                id: 2,
                widget_type: "b",
            },
        ];

        let view1 = DynForEach::new(
            items1,
            |item| item.id,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );
        let mut element = view1.build(&mut ctx);

        let items2 = vec![Item {
            id: 1,
            widget_type: "a",
        }];

        let view2 = DynForEach::new(
            items2,
            |item| item.id,
            |_| Box::new(Empty) as Box<dyn AnyView>,
        );
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.len(), 1);
    }

    #[test]
    fn test_dyn_for_each_lifecycle_unmount() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let unmount_count = Arc::new(AtomicU32::new(0));

        let items1 = vec![1, 2, 3];
        let uc = unmount_count.clone();

        let view1 = DynForEach::new(
            items1,
            |&id| id,
            move |_| -> Box<dyn AnyView> {
                Box::new(TrackedView {
                    unmount_count: uc.clone(),
                })
            },
        );
        let mut element = view1.build(&mut ctx);
        let mut mount_ctx = test_mount_context();
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Unmount all
        let runtime = mount_ctx.runtime_context().clone();
        Reconciler::unmount_tree(&mut element, &runtime);

        assert_eq!(unmount_count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn test_dyn_for_each_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let items = vec![1, 2, 3];

        let view = DynForEach::new(
            items,
            |&id| id,
            |_| -> Box<dyn AnyView> { Box::new(RectView::new().size(100.0, 30.0)) },
        );
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // 3 items x 30px height each = 90px total height
        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 90.0);
    }

    #[test]
    fn test_dyn_for_each_children_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![1, 2, 3];
        let view = DynForEach::new(items, |&id| id, |_| -> Box<dyn AnyView> { Box::new(Empty) });
        let element = view.build(&mut ctx);

        assert_eq!(Element::children(&element).len(), 3);
    }

    // Tracked view for lifecycle testing
    struct TrackedView {
        unmount_count: Arc<AtomicU32>,
    }

    struct TrackedElement {
        unmount_count: Arc<AtomicU32>,
    }

    impl View for TrackedView {
        type Element = TrackedElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            TrackedElement {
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
        fn on_unmount(&mut self, _ctx: &LifecycleContext) {
            self.unmount_count.fetch_add(1, Ordering::SeqCst);
        }
    }
}

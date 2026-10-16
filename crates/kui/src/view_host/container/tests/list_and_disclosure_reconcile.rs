//! A list row, a disclosure header and a disclosure body are reconciled like
//! any other child.
//!
//! A reactive write below one of them leaves the whole path clean, so the
//! frames that follow skip reconcile and a boundary above replays its capture.
//! A `Reactive::scope` placed directly in one of those slots re-runs on its
//! own write. A child a parent builds while it is reconciled, in these slots
//! or behind a view that switches its element type, joins the tree settled
//! and is described once; the child it replaces is unmounted.

use super::*;
use crate::component::{AnyElement, CanvasView};
use crate::composites::{Disclosure, Indicator, List, ListElement};
use crate::layout::{Point, Rect};

fn paints_text_ending(primitives: &[Primitive], expected: char) -> bool {
    primitives.iter().any(|primitive| match primitive {
        Primitive::Text(text) => text.content.ends_with(expected),
        Primitive::Group(group) => paints_text_ending(&group.primitives, expected),
        _ => false,
    })
}

/// The first element, parents before children, that `matches`.
fn find_element<'a>(
    element: &'a dyn AnyElement,
    matches: &dyn Fn(&dyn AnyElement) -> bool,
) -> Option<&'a dyn AnyElement> {
    if matches(element) {
        return Some(element);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_element(child.as_ref(), matches))
}

fn is_list(element: &dyn AnyElement) -> bool {
    element.as_any().is::<ListElement>()
}

fn mounted(factory: ViewFactory) -> ViewContainer {
    let (runtime, wake) = test_runtime_and_channel();
    let mut container = ViewContainer::new(factory, runtime, wake);
    container.resize(Size::new(300.0, 100.0));
    container.rebuild();
    container.layout();
    container
}

/// Mount a view whose one boundary paints `value` as the last character of a
/// text, then write `value` twice. Each write must reach the paint through a
/// new capture, and the three frames after it must find a clean tree and
/// replay that capture.
fn each_write_is_captured_once(factory: ViewFactory, value: &Observable<i32>) {
    let mut container = mounted(factory);
    let mut capture = {
        let recorded = container.render_recorded();
        assert!(paints_text_ending(recorded.primitives(), '0'));
        recorded.boundary_slices()[0].capture_id
    };

    for (next, digit) in [(1, '1'), (2, '2')] {
        value.set(next);
        container.rebuild();
        container.layout();
        let written = {
            let recorded = container.render_recorded();
            assert_eq!(recorded.boundary_slices().len(), 1);
            assert!(
                paints_text_ending(recorded.primitives(), digit),
                "write {next} must reach the recorded paint"
            );
            recorded.boundary_slices()[0].capture_id
        };
        assert_ne!(written, capture, "write {next} must be captured");
        capture = written;

        for frame in 0..3 {
            assert!(
                !container.reconciler().root().unwrap().any_dirty(),
                "write {next}, frame {frame}: the reconciled path must be clean"
            );
            assert!(!container.needs_rebuild());
            assert!(!container.dirty_registry().has_dirty());
            container.layout();
            let recorded = container.render_recorded();
            assert_eq!(recorded.boundary_slices().len(), 1);
            assert_eq!(
                recorded.boundary_slices()[0].capture_id,
                capture,
                "write {next}, frame {frame}: an unchanged list must replay its capture"
            );
        }
    }
}

#[test]
fn a_scope_placed_directly_as_a_row_reruns_on_its_own_write() {
    let value = Observable::new(0);
    let source = value.clone();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            List::new(vec![()], move |_| {
                let source = source.clone();
                Reactive::scope(move |ctx| TextView::new(format!("row {}", ctx.read(&source))))
            })
            .repaint_boundary(),
        )
    });
    each_write_is_captured_once(factory, &value);
}

#[test]
fn a_scope_placed_directly_as_a_header_reruns_on_its_own_write() {
    let value = Observable::new(0);
    let source = value.clone();
    let fixture = crate::test_redraw::test_redraw_harness();
    let expanded = fixture.binding(false);
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            Disclosure::new(
                expanded,
                Reactive::scope(move |ctx| TextView::new(format!("header {}", ctx.read(&source)))),
                Empty,
            )
            .repaint_boundary(),
        )
    });
    each_write_is_captured_once(factory, &value);
}

#[test]
fn a_scope_placed_directly_as_a_body_reruns_on_its_own_write() {
    let value = Observable::new(0);
    let source = value.clone();
    let fixture = crate::test_redraw::test_redraw_harness();
    let expanded = fixture.binding(true);
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            Disclosure::new(
                expanded,
                Empty,
                Reactive::scope(move |ctx| TextView::new(format!("body {}", ctx.read(&source)))),
            )
            .repaint_boundary(),
        )
    });
    each_write_is_captured_once(factory, &value);
}

#[test]
fn a_write_below_a_row_leaves_the_list_clean() {
    let value = Observable::new(0);
    let source = value.clone();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            List::new(vec![()], move |_| {
                let source = source.clone();
                Reactive::scope(move |ctx| TextView::new(format!("row {}", ctx.read(&source))))
                    .frame_size(140.0, 20.0)
            })
            .repaint_boundary(),
        )
    });
    each_write_is_captured_once(factory, &value);
}

#[test]
fn a_write_below_a_header_leaves_the_disclosure_clean() {
    let value = Observable::new(0);
    let source = value.clone();
    let fixture = crate::test_redraw::test_redraw_harness();
    let expanded = fixture.binding(false);
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            Disclosure::new(
                expanded,
                Reactive::scope(move |ctx| TextView::new(format!("header {}", ctx.read(&source))))
                    .frame_size(140.0, 20.0),
                Empty,
            )
            .repaint_boundary(),
        )
    });
    each_write_is_captured_once(factory, &value);
}

#[test]
fn a_write_below_a_body_leaves_the_disclosure_clean() {
    let value = Observable::new(0);
    let source = value.clone();
    let fixture = crate::test_redraw::test_redraw_harness();
    let expanded = fixture.binding(true);
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            Disclosure::new(
                expanded,
                Empty,
                Reactive::scope(move |ctx| TextView::new(format!("body {}", ctx.read(&source))))
                    .frame_size(140.0, 20.0),
            )
            .repaint_boundary(),
        )
    });
    each_write_is_captured_once(factory, &value);
}

/// One write inside one row of a list under a boundary costs one description
/// of that row and one capture. Every later frame, whether nothing changed or
/// something outside the boundary did, replays the capture: no row is
/// described and no row body is rendered.
#[test]
fn a_row_write_is_captured_once_and_later_frames_replay_it() {
    let value = Observable::new(0);
    let status = Observable::new(0);
    let row_descriptions = Arc::new(AtomicUsize::new(0));
    let body_renders = Arc::new(AtomicUsize::new(0));
    let counted = body_renders.clone();
    let body = CanvasView::new(move |ctx, size| {
        counted.fetch_add(1, Ordering::Relaxed);
        ctx.fill_rect(Rect::new(Point::ZERO, size), Color::BLUE);
    });
    let factory: ViewFactory = {
        let value = value.clone();
        let status = status.clone();
        let row_descriptions = row_descriptions.clone();
        Box::new(move || {
            Box::new(VStack::new((
                Reactive::scope(move |ctx| TextView::new(format!("status {}", ctx.read(&status)))),
                List::new(vec![0, 1, 2], move |row: &i32| {
                    row_descriptions.fetch_add(1, Ordering::Relaxed);
                    let row = *row;
                    let value = value.clone();
                    HStack::new((
                        Reactive::scope(move |ctx| {
                            let shown = if row == 1 { ctx.read(&value) } else { 0 };
                            TextView::new(format!("row {row} shows {shown}"))
                        }),
                        body.clone().frame_size(40.0, 10.0),
                    ))
                })
                .repaint_boundary(),
            )))
        })
    };
    let mut container = mounted(factory);
    let first = container.render_recorded().boundary_slices()[0].capture_id;
    let described = row_descriptions.load(Ordering::Relaxed);

    value.set(7);
    container.rebuild();
    container.layout();
    let capture = {
        let recorded = container.render_recorded();
        assert!(paints_text_ending(recorded.primitives(), '7'));
        recorded.boundary_slices()[0].capture_id
    };
    assert_ne!(capture, first, "the written row must be captured");
    assert_eq!(
        row_descriptions.load(Ordering::Relaxed),
        described + 1,
        "only the written row is described again"
    );
    let rendered = body_renders.load(Ordering::Relaxed);

    for frame in 0..3 {
        container.layout();
        let recorded = container.render_recorded();
        assert_eq!(
            recorded.boundary_slices()[0].capture_id,
            capture,
            "quiet frame {frame}"
        );
    }

    status.set(1);
    container.rebuild();
    container.layout();
    {
        let recorded = container.render_recorded();
        assert!(paints_text_ending(recorded.primitives(), '1'));
        assert_eq!(recorded.boundary_slices().len(), 1);
        assert_eq!(
            recorded.boundary_slices()[0].capture_id,
            capture,
            "a write outside the boundary must not recapture the list"
        );
    }

    assert_eq!(
        body_renders.load(Ordering::Relaxed),
        rendered,
        "no row body may render after the frame that captured the write"
    );
    assert_eq!(
        row_descriptions.load(Ordering::Relaxed),
        described + 1,
        "no row may be described after the frame that reconciled the write"
    );
}

#[test]
fn a_row_count_change_lays_out_the_new_rows() {
    let count = Observable::new(2usize);
    let source = count.clone();
    let factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx| {
            List::new((0..ctx.read(&source)).collect(), |_: &usize| {
                RectView::filled(Color::RED).size(40.0, 10.0)
            })
        }))
    });
    let mut container = mounted(factory);
    let list = |container: &ViewContainer| {
        let list = find_element(container.reconciler().root().unwrap(), &is_list).unwrap();
        let rows: Vec<ElementId> = list.children().iter().map(|row| row.element_id()).collect();
        (list.element_id(), rows)
    };
    let (list_id, rows) = list(&container);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        container.element_bounds(list_id).unwrap().size,
        Size::new(40.0, 20.0)
    );
    let structural = container.reconciler().structural_version();

    count.set(3);
    container.rebuild();
    container.layout();

    let (same_list, rows) = list(&container);
    assert_eq!(same_list, list_id, "the list keeps its identity");
    assert_eq!(rows.len(), 3);
    assert_eq!(
        container.element_bounds(list_id).unwrap().size,
        Size::new(40.0, 30.0)
    );
    assert_eq!(
        container.element_bounds(rows[2]).unwrap(),
        Rect::from_xywh(0.0, 20.0, 40.0, 10.0)
    );
    assert!(
        container.reconciler().structural_version() > structural,
        "a row-count change is a structure change"
    );
}

/// A field the list or the disclosure lays itself out from moves its children
/// on the frame it changes, through the incremental layout pass.
#[test]
fn an_own_layout_field_change_moves_the_children_without_a_full_relayout() {
    let wide = Observable::new(false);
    let fixture = crate::test_redraw::test_redraw_harness();
    let expanded = fixture.binding(false);
    let source = wide.clone();
    let factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx| {
            let wide = ctx.read(&source);
            VStack::new((
                List::new(vec![(), ()], |_| {
                    RectView::filled(Color::RED).size(40.0, 10.0)
                })
                .spacing(if wide { 12.0 } else { 0.0 }),
                Disclosure::new(
                    expanded.clone(),
                    RectView::filled(Color::BLUE).size(40.0, 10.0),
                    Empty,
                )
                .indicator(if wide {
                    Indicator::Leading
                } else {
                    Indicator::Trailing
                }),
            ))
        }))
    });
    let mut container = mounted(factory);
    let stack = find_element(container.reconciler().root().unwrap(), &|element| {
        element
            .children()
            .first()
            .is_some_and(|child| is_list(child.as_ref()))
    })
    .unwrap();
    let second_row = stack.children()[0].children()[1].element_id();
    let header = stack.children()[1].children()[0].element_id();
    let row_before = container.element_bounds(second_row).unwrap();
    let header_before = container.element_bounds(header).unwrap();
    let full = container.full_relayout_passes();
    let structural = container.reconciler().structural_version();

    wide.set(true);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.element_bounds(second_row).unwrap().origin.y,
        row_before.origin.y + 12.0,
        "the new spacing must move the second row"
    );
    // A leading caret reserves a slot of two caret half-sizes plus the gap.
    assert_eq!(
        container.element_bounds(header).unwrap().origin.x,
        header_before.origin.x + 14.0,
        "a leading caret must push the header past its slot"
    );
    assert_eq!(container.full_relayout_passes(), full);
    assert_eq!(container.reconciler().structural_version(), structural);
}

#[derive(Clone, Copy, PartialEq)]
enum Built {
    Rows,
    RowContent,
    BodyAppears,
    BodyDisappears,
    /// A boxed view of another element type replaces the one in its slot.
    SwitchedView,
    /// A wrapper keeps its element and replaces a content of another type.
    WrapperContent,
}

/// Rows, a body, a row content and the content of a switched slot built while
/// the tree is reconciled do not leave the path above them marked: the frames
/// after the structure change replay the capture taken on it.
fn children_built_during_a_rebuild_leave_the_tree_clean(built: Built) {
    use std::sync::Mutex;

    let flag = Observable::new(false);
    let source = flag.clone();
    let expanded: Arc<Mutex<Option<Binding<bool>>>> = Arc::default();
    let published = expanded.clone();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            Reactive::scope(move |ctx| {
                let on = ctx.read(&source);
                let view: Box<dyn AnyView> = match built {
                    Built::Rows => {
                        Box::new(List::new(if on { vec![(), ()] } else { vec![()] }, |_| {
                            RectView::filled(Color::RED).size(10.0, 10.0)
                        }))
                    }
                    // Two list types share one element type, so the row is
                    // kept and its content is replaced.
                    Built::RowContent if on => Box::new(List::new(vec![()], |_| {
                        HStack::new((
                            RectView::filled(Color::RED).size(10.0, 10.0),
                            TextView::new("row"),
                        ))
                    })),
                    Built::RowContent => Box::new(List::new(vec![()], |_| TextView::new("row"))),
                    Built::SwitchedView if on => Box::new(HStack::new((
                        RectView::filled(Color::RED).size(10.0, 10.0),
                        TextView::new("row"),
                    ))),
                    Built::SwitchedView => Box::new(RectView::filled(Color::RED).size(10.0, 10.0)),
                    // Two opacity wrappers share one element type, so the
                    // wrapper is kept and its content is replaced.
                    Built::WrapperContent if on => Box::new(
                        HStack::new((
                            RectView::filled(Color::RED).size(10.0, 10.0),
                            TextView::new("row"),
                        ))
                        .opacity(1.0),
                    ),
                    Built::WrapperContent => {
                        Box::new(RectView::filled(Color::RED).size(10.0, 10.0).opacity(1.0))
                    }
                    Built::BodyAppears | Built::BodyDisappears => {
                        let binding = ctx.state(0, || built == Built::BodyDisappears);
                        *published.lock().unwrap() = Some(binding.clone());
                        Box::new(Disclosure::new(
                            binding,
                            TextView::new("header"),
                            HStack::new((
                                RectView::filled(Color::RED).size(10.0, 10.0),
                                TextView::new("body"),
                            )),
                        ))
                    }
                };
                DynView::new(view)
            })
            .repaint_boundary(),
        )
    });
    let mut container = mounted(factory);
    let before = container.render_recorded().boundary_slices()[0].capture_id;
    let structural = container.reconciler().structural_version();

    let binding = expanded.lock().unwrap().clone();
    match binding {
        Some(binding) => binding.set(built == Built::BodyAppears),
        None => flag.set(true),
    }
    container.rebuild();
    container.layout();
    let capture = container.render_recorded().boundary_slices()[0].capture_id;
    assert_ne!(capture, before, "the change must be captured");
    assert!(
        container.reconciler().structural_version() > structural,
        "the change is structural"
    );

    for frame in 0..3 {
        assert!(
            !container.reconciler().root().unwrap().any_dirty(),
            "frame {frame}: the reconciled path must be clean"
        );
        container.layout();
        assert_eq!(
            container.render_recorded().boundary_slices()[0].capture_id,
            capture,
            "frame {frame}: an unchanged tree must replay its capture"
        );
    }
}

#[test]
fn rows_built_by_a_row_count_change_leave_the_tree_clean() {
    children_built_during_a_rebuild_leave_the_tree_clean(Built::Rows);
}

#[test]
fn a_row_content_built_by_a_type_change_leaves_the_tree_clean() {
    children_built_during_a_rebuild_leave_the_tree_clean(Built::RowContent);
}

#[test]
fn a_body_built_by_an_expansion_leaves_the_tree_clean() {
    children_built_during_a_rebuild_leave_the_tree_clean(Built::BodyAppears);
}

#[test]
fn a_collapse_leaves_the_tree_clean() {
    children_built_during_a_rebuild_leave_the_tree_clean(Built::BodyDisappears);
}

#[test]
fn a_view_built_by_an_element_type_switch_leaves_the_tree_clean() {
    children_built_during_a_rebuild_leave_the_tree_clean(Built::SwitchedView);
}

#[test]
fn a_wrapper_content_built_by_a_type_change_leaves_the_tree_clean() {
    children_built_during_a_rebuild_leave_the_tree_clean(Built::WrapperContent);
}

/// What a [`Tracked`] child has been through.
#[derive(Default)]
struct Life {
    mounts: AtomicUsize,
    unmounts: AtomicUsize,
    rebuilds: AtomicUsize,
}

impl Life {
    /// Mounts, unmounts and rebuilds so far.
    fn counts(&self) -> [usize; 3] {
        [&self.mounts, &self.unmounts, &self.rebuilds].map(|count| count.load(Ordering::Relaxed))
    }
}

/// A child that counts its mounts, unmounts and rebuilds, and reads `watched`
/// in a scope below it, so that it holds one subscription while it is mounted.
/// Each `KIND` is a view with its own element type.
#[derive(Clone)]
struct Tracked<const KIND: u8> {
    life: Arc<Life>,
    watched: Observable<i32>,
}

struct TrackedElement<const KIND: u8> {
    id: ElementId,
    life: Arc<Life>,
    reader: [crate::component::ElementNode; 1],
    dirty: crate::component::DirtyFlags,
}

impl<const KIND: u8> Tracked<KIND> {
    fn reader(&self) -> impl View {
        let watched = self.watched.clone();
        Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _ = ctx.read(&watched);
            Empty
        })
    }
}

impl<const KIND: u8> View for Tracked<KIND> {
    type Element = TrackedElement<KIND>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        TrackedElement {
            id: ElementId::new(),
            life: Arc::clone(&self.life),
            reader: [self.reader().build_any(ctx)],
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.life.rebuilds.fetch_add(1, Ordering::Relaxed);
        let (changed, _) = crate::reconciler::Reconciler::reconcile_any(
            &self.reader(),
            element.reader[0].as_mut(),
            ctx,
        );
        element.dirty.clear_rebuild();
        changed
    }
}

impl<const KIND: u8> Element for TrackedElement<KIND> {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let _ = ctx.layout_child(&mut self.reader[0], constraints, false);
        constraints.constrain(Size::new(10.0, 10.0))
    }

    fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn children(&self) -> &[crate::component::ElementNode] {
        &self.reader
    }

    fn children_mut(&mut self) -> &mut [crate::component::ElementNode] {
        &mut self.reader
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_lifecycle(&self) -> Option<&dyn crate::component::Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn crate::component::Lifecycle> {
        Some(self)
    }
}

impl<const KIND: u8> crate::component::Lifecycle for TrackedElement<KIND> {
    fn on_mount(&mut self, _ctx: &mut crate::lifecycle::MountContext) {
        self.life.mounts.fetch_add(1, Ordering::Relaxed);
    }

    fn on_unmount(&mut self, _ctx: &crate::lifecycle::LifecycleContext) {
        self.life.unmounts.fetch_add(1, Ordering::Relaxed);
    }
}

/// The slot of a list or a disclosure whose child a change replaces.
#[derive(Clone, Copy, PartialEq)]
enum Replaced {
    RowContent,
    Header,
    Body,
    /// A row count change builds every row again.
    Rows,
}

/// Mount `slot` holding one tracked child, then replace that child. The old
/// child is unmounted once and gives up its subscription. The child built in
/// its place is mounted by the same pass and is not described a second time:
/// the view that built it is the one a rebuild would compare it with.
fn a_replaced_child_is_unmounted_and_its_replacement_is_described_once(slot: Replaced) {
    let flag = Observable::new(false);
    let source = flag.clone();
    let watched = Observable::new(0);
    let old = Arc::new(Life::default());
    let new = Arc::new(Life::default());
    let before = Tracked::<0> {
        life: Arc::clone(&old),
        watched: watched.clone(),
    };
    // A row count change keeps the content type and builds two rows of it.
    let after = Tracked::<1> {
        life: Arc::clone(&new),
        watched: watched.clone(),
    };
    let again = Tracked::<0> {
        life: Arc::clone(&new),
        watched: watched.clone(),
    };
    let fixture = crate::test_redraw::test_redraw_harness();
    let expanded = fixture.binding(true);
    let factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx| {
            let on = ctx.read(&source);
            let view: Box<dyn AnyView> = match (slot, on) {
                (Replaced::RowContent | Replaced::Rows, false) => {
                    let before = before.clone();
                    Box::new(List::new(vec![()], move |_| before.clone()))
                }
                (Replaced::RowContent, true) => {
                    let after = after.clone();
                    Box::new(List::new(vec![()], move |_| after.clone()))
                }
                (Replaced::Rows, true) => {
                    let again = again.clone();
                    Box::new(List::new(vec![(), ()], move |_| again.clone()))
                }
                (Replaced::Header, false) => {
                    Box::new(Disclosure::new(expanded.clone(), before.clone(), Empty))
                }
                (Replaced::Header, true) => {
                    Box::new(Disclosure::new(expanded.clone(), after.clone(), Empty))
                }
                (Replaced::Body, false) => {
                    Box::new(Disclosure::new(expanded.clone(), Empty, before.clone()))
                }
                (Replaced::Body, true) => {
                    Box::new(Disclosure::new(expanded.clone(), Empty, after.clone()))
                }
            };
            DynView::new(view)
        }))
    });
    let mut container = mounted(factory);
    assert_eq!(old.counts()[..2], [1, 0], "mounted");
    assert_eq!(watched.subscriber_count(), 1);
    let built = if slot == Replaced::Rows { 2 } else { 1 };

    flag.set(true);
    container.rebuild();

    assert_eq!(
        old.counts()[..2],
        [1, 1],
        "the replaced child is unmounted once"
    );
    assert_eq!(
        watched.subscriber_count(),
        built,
        "the replaced child gave up its subscription"
    );
    assert_eq!(
        new.counts(),
        [built, 0, 0],
        "the built child is mounted and not described again"
    );
    assert!(!container.reconciler().root().unwrap().any_dirty());
}

#[test]
fn a_replaced_row_content_is_unmounted_and_its_replacement_is_described_once() {
    a_replaced_child_is_unmounted_and_its_replacement_is_described_once(Replaced::RowContent);
}

#[test]
fn a_replaced_header_is_unmounted_and_its_replacement_is_described_once() {
    a_replaced_child_is_unmounted_and_its_replacement_is_described_once(Replaced::Header);
}

#[test]
fn a_replaced_body_is_unmounted_and_its_replacement_is_described_once() {
    a_replaced_child_is_unmounted_and_its_replacement_is_described_once(Replaced::Body);
}

#[test]
fn rows_replaced_by_a_count_change_are_unmounted_and_the_new_rows_are_described_once() {
    a_replaced_child_is_unmounted_and_its_replacement_is_described_once(Replaced::Rows);
}

/// A child that creates element state when it is built and reports the value
/// it finds in that slot when it is rebuilt.
struct Remembering(Arc<AtomicUsize>);

struct RememberingElement(ElementId);

impl View for Remembering {
    type Element = RememberingElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let _ = ctx.element_state(0, || 41_usize);
        RememberingElement(ElementId::new())
    }

    fn rebuild(&self, _element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let (_, found) = ctx.element_state(0, || 7_usize);
        self.0.store(found, Ordering::Relaxed);
        false
    }
}

impl Element for RememberingElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(10.0, 10.0))
    }

    fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.0
    }
}

/// Build and rebuild run under the child's own id, so the state a row, a
/// header or a body creates when it is built is the state it reads afterwards.
#[test]
fn a_child_reads_the_state_it_created_when_it_was_built() {
    let row = Arc::new(AtomicUsize::new(0));
    let header = Arc::new(AtomicUsize::new(0));
    let body = Arc::new(AtomicUsize::new(0));
    let found = [row.clone(), header.clone(), body.clone()];
    let fixture = crate::test_redraw::test_redraw_harness();
    let expanded = fixture.binding(true);
    let factory: ViewFactory = Box::new(move || {
        Box::new(VStack::new((
            List::new(vec![()], move |_| Remembering(row.clone())),
            Disclosure::new(expanded, Remembering(header), Remembering(body)),
        )))
    });
    let _container = mounted(factory);

    for (slot, found) in ["row", "header", "body"].into_iter().zip(found) {
        assert_eq!(found.load(Ordering::Relaxed), 41, "{slot}");
    }
}

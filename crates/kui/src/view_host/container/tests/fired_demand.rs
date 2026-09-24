//! Fired Layout targets re-lay only their node's relayout boundary
//! (KUI v2 V1, PERF-06).

use super::*;
use crate::component::{BuildContext, LayoutCtx};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Size};
use crate::render::RenderContext;

#[derive(Clone)]
struct LayoutProbe {
    id: ElementId,
    layouts: Arc<AtomicUsize>,
}

struct LayoutProbeElement {
    id: ElementId,
    layouts: Arc<AtomicUsize>,
}

impl View for LayoutProbe {
    type Element = LayoutProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        LayoutProbeElement {
            id: self.id,
            layouts: Arc::clone(&self.layouts),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.layouts = Arc::clone(&self.layouts);
        false
    }
}

impl Element for LayoutProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.layouts.fetch_add(1, Ordering::SeqCst);
        constraints.constrain(Size::new(40.0, 20.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

#[test]
fn a_fired_layout_target_relays_its_node_and_not_its_sibling() {
    let probe_id = ElementId::new();
    let probe_layouts = Arc::new(AtomicUsize::new(0));
    let sibling_layouts = Arc::new(AtomicUsize::new(0));
    let probe = LayoutProbe {
        id: probe_id,
        layouts: Arc::clone(&probe_layouts),
    };
    let sibling = LayoutProbe {
        id: ElementId::new(),
        layouts: Arc::clone(&sibling_layouts),
    };
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(move || Box::new(VStack::new((probe.clone(), sibling.clone()))));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    let probe_before = probe_layouts.load(Ordering::SeqCst);
    let sibling_before = sibling_layouts.load(Ordering::SeqCst);
    let full_before = container.full_relayout_passes();

    let _frames =
        container
            .scheduler()
            .on_frame(Lane::Layout, Activity::Essential, Some(probe_id), |_| {
                ControlFlow::Break
            });
    let fired = container
        .scheduler()
        .fire_at(container.scheduler().current_frame_time());
    assert_eq!(fired.layout_targets, vec![probe_id]);
    container.layout();

    assert_eq!(
        probe_layouts.load(Ordering::SeqCst),
        probe_before + 1,
        "the target re-lays"
    );
    assert_eq!(
        sibling_layouts.load(Ordering::SeqCst),
        sibling_before,
        "the clean sibling stays a layout-owner cache hit"
    );
    assert_eq!(
        container.full_relayout_passes(),
        full_before,
        "a fired Layout target is never a full relayout (PERF-06)"
    );
}

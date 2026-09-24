//! [`Lifecycle`] impl for [`ScrollViewElement`].

use std::sync::Arc;

use crate::component::Lifecycle;
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::scheduler::TickerProvider;

use super::activity::ScrollActivity;
use super::element::ScrollViewElement;

impl Lifecycle for ScrollViewElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let scheduler = Arc::clone(ctx.scheduler());
        // All scrollbar visuals are paint-only. The interactive slot remains
        // fixed at `thickness_expanded`, while render reads the animated strip
        // thickness from shared state.
        self.scrollbar_opacity.attach(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        self.scrollbar_strip_thickness.attach(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        self.scrollbar_track_alpha.attach(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        self.mount_ctx = Some(ctx.clone());
        // Passive momentum ticker. Its callback attributes the next layout
        // to this ScrollView instead of using the scheduler's coarse full-tree
        // layout channel. Created stopped and started while momentum is active.
        let layout_marker = ctx
            .dirty_registry()
            .cloned()
            .map(|registry| (registry, self.id));
        self.momentum_ticker = Some(
            scheduler
                .new_ticker(Box::new(move |_| {
                    if let Some((registry, id)) = &layout_marker {
                        registry.record_layout_changed(*id);
                        registry.mark_dirty_with_kind(*id, crate::component::DirtyKind::Paint);
                    }
                }))
                .schedules_layout(false)
                .label("ScrollView.momentum")
                .build(),
        );
        if let Some(registry) = ctx.dirty_registry() {
            self.momentum
                .attach(scheduler.clone(), registry.clone(), self.id);
        }
        self.scheduler = Some(scheduler);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.scrollbar_idle_handle = None;
        {
            let mut shared = self.shared.lock();
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = None;
        }
        self.scrollbar_opacity.detach();
        self.scrollbar_strip_thickness.detach();
        self.scrollbar_track_alpha.detach();
        self.momentum.detach();
        self.momentum_ticker = None;
        self.scheduler = None;
        self.mount_ctx = None;
        self.activity = ScrollActivity::Idle;
        // Active scrollbar drag (if any) lives on the host's
        // PointerSession, not on this element. Unmounting does NOT cancel
        // it — the dispatcher's id-keyed routing simply finds nothing on
        // the next move and the session ends on its declared conditions.
    }
}

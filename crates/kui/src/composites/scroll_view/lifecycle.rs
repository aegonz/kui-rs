//! [`Lifecycle`] impl for [`ScrollViewElement`].

use std::sync::Arc;

use crate::component::Lifecycle;
use crate::lifecycle::{LifecycleContext, MountContext};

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
        // The momentum keep-alive registration is created by the first
        // momentum run (`refresh_momentum_ticker`), not here: registering
        // wakes the host, and a mount alone has no frame to ask for.
        self.mount_ctx = Some(ctx.clone());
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

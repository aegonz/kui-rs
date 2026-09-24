//! Per-window service handles bundled into a single value.
//!
//! `ComponentServices` is the seam between [`crate::component::BuildContext`] /
//! [`crate::component::LayoutContext`] / [`crate::lifecycle::MountContext`] and
//! the per-window resources they expose to component code (scheduler binding,
//! matched-geometry registry, and — as Phase 3/4 lands — clipboard, command
//! registry, IME state, accessibility announcer, pointer tracker).
//!
//! Without this seam, every new service widens every context type and every
//! constructor in the tree. With it, contexts thread one cheap handle and grow
//! without churn at the call sites that pass them.
//!
//! # Cheapness
//!
//! Each service inside `ComponentServices` is itself a cheaply-cloneable
//! `Arc<...>` handle (e.g. [`SchedulerBinding`] is wrapped in `Arc<…>`,
//! [`MatchedGeometryRegistry`] is `Arc<Mutex<…>>`). Cloning a
//! `ComponentServices` is therefore the price of cloning each contained `Arc`.
//! That is acceptable for the small number of services involved; if the bundle
//! grows large enough to make per-frame clones expensive we can wrap the inner
//! struct itself in `Arc` to drop to a single refcount bump.

use std::sync::Arc;

use crate::accessibility::Announcer;
use crate::animation::MatchedGeometryRegistry;
use crate::app::ClipboardService;
use crate::command::CommandRegistry;
use crate::scheduler::SchedulerBinding;

/// Bundle of per-window service handles threaded through component contexts.
///
/// Construct one with [`ComponentServices::new`], populate fields with
/// [`Self::with_scheduler`] / [`Self::with_matched_geometry`], then pass the
/// same value into every context that should see those services.
///
/// Any field may be absent (e.g. tests that don't set up a scheduler).
/// Component code reads through the optional accessors and degrades gracefully
/// when a service is missing — the same contract the contexts already
/// established before this seam.
#[derive(Clone, Default)]
pub struct ComponentServices {
    scheduler: Option<Arc<SchedulerBinding>>,
    matched_geometry: Option<MatchedGeometryRegistry>,
    clipboard: Option<Arc<dyn ClipboardService>>,
    command_registry: Option<CommandRegistry>,
    announcer: Option<Announcer>,
}

impl ComponentServices {
    /// An empty service bundle. Equivalent to [`Default::default`].
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Install or replace the per-window [`SchedulerBinding`].
    #[inline]
    #[must_use]
    pub fn with_scheduler(mut self, scheduler: Arc<SchedulerBinding>) -> Self {
        self.scheduler = Some(scheduler);
        self
    }

    /// Install or replace the matched-geometry registry handle.
    #[inline]
    #[must_use]
    pub fn with_matched_geometry(mut self, registry: MatchedGeometryRegistry) -> Self {
        self.matched_geometry = Some(registry);
        self
    }

    /// Mutably install or replace the per-window [`SchedulerBinding`].
    #[inline]
    pub fn set_scheduler(&mut self, scheduler: Arc<SchedulerBinding>) {
        self.scheduler = Some(scheduler);
    }

    /// Mutably install or replace the matched-geometry registry.
    #[inline]
    pub fn set_matched_geometry(&mut self, registry: MatchedGeometryRegistry) {
        self.matched_geometry = Some(registry);
    }

    /// Install or replace the clipboard service.
    #[inline]
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: Arc<dyn ClipboardService>) -> Self {
        self.clipboard = Some(clipboard);
        self
    }

    /// Mutably install or replace the clipboard service.
    #[inline]
    pub fn set_clipboard(&mut self, clipboard: Arc<dyn ClipboardService>) {
        self.clipboard = Some(clipboard);
    }

    /// Install or replace the app-level command registry.
    #[inline]
    #[must_use]
    pub fn with_command_registry(mut self, registry: CommandRegistry) -> Self {
        self.command_registry = Some(registry);
        self
    }

    /// Mutably install or replace the app-level command registry.
    #[inline]
    pub fn set_command_registry(&mut self, registry: CommandRegistry) {
        self.command_registry = Some(registry);
    }

    /// The per-window [`SchedulerBinding`], if installed.
    #[inline]
    #[must_use]
    pub fn scheduler(&self) -> Option<&Arc<SchedulerBinding>> {
        self.scheduler.as_ref()
    }

    /// The matched-geometry registry handle, if installed.
    #[inline]
    #[must_use]
    pub fn matched_geometry(&self) -> Option<&MatchedGeometryRegistry> {
        self.matched_geometry.as_ref()
    }

    /// The clipboard service handle, if installed.
    #[inline]
    #[must_use]
    pub fn clipboard(&self) -> Option<&Arc<dyn ClipboardService>> {
        self.clipboard.as_ref()
    }

    /// The app-level command registry handle, if installed.
    #[inline]
    #[must_use]
    pub fn command_registry(&self) -> Option<&CommandRegistry> {
        self.command_registry.as_ref()
    }

    /// Install or replace the live-region announcer.
    #[inline]
    #[must_use]
    pub fn with_announcer(mut self, announcer: Announcer) -> Self {
        self.announcer = Some(announcer);
        self
    }

    /// Mutably install or replace the live-region announcer.
    #[inline]
    pub fn set_announcer(&mut self, announcer: Announcer) {
        self.announcer = Some(announcer);
    }

    /// The live-region announcer handle, if installed.
    #[inline]
    #[must_use]
    pub fn announcer(&self) -> Option<&Announcer> {
        self.announcer.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::sync::mpsc;

    use crate::animation::{AnimationClock, FakeAnimationClock};

    fn make_scheduler(tx: mpsc::Sender<()>) -> Arc<SchedulerBinding> {
        let clock = Arc::new(FakeAnimationClock::new(Instant::now())) as Arc<dyn AnimationClock>;
        SchedulerBinding::new(clock, tx)
    }

    #[tokio::test]
    async fn services_default_is_empty() {
        let services = ComponentServices::new();
        assert!(services.scheduler().is_none());
        assert!(services.matched_geometry().is_none());
    }

    #[test]
    fn with_scheduler_installs_handle() {
        let (tx, _rx) = mpsc::channel(4);
        let scheduler = make_scheduler(tx);
        let services = ComponentServices::new().with_scheduler(Arc::clone(&scheduler));
        let installed = services.scheduler().expect("scheduler installed");
        // Cheap-clone: inner pointer is shared.
        assert!(Arc::ptr_eq(installed, &scheduler));
    }

    #[test]
    fn with_matched_geometry_installs_registry() {
        let registry = MatchedGeometryRegistry::default();
        let services = ComponentServices::new().with_matched_geometry(registry.clone());
        assert!(services.matched_geometry().is_some());
        // Same Arc-shared state.
        services.matched_geometry().unwrap().begin_layout();
        registry.begin_layout();
    }

    #[test]
    fn setters_replace_handles() {
        let mut services = ComponentServices::new();
        let (tx, _rx) = mpsc::channel(4);
        let scheduler = make_scheduler(tx);
        services.set_scheduler(scheduler);
        services.set_matched_geometry(MatchedGeometryRegistry::default());
        assert!(services.scheduler().is_some());
        assert!(services.matched_geometry().is_some());
    }

    #[test]
    fn with_clipboard_installs_handle() {
        use crate::app::MemoryClipboardService;
        let services = ComponentServices::new().with_clipboard(MemoryClipboardService::shared());
        let cb = services.clipboard().expect("clipboard installed");
        cb.write_text("hello").unwrap();
        assert_eq!(cb.read_text().unwrap(), "hello");
    }

    #[test]
    fn with_command_registry_installs_registry() {
        use crate::command::CommandRegistry;
        use crate::input::{Command, CommandDescriptor};
        let registry = CommandRegistry::new();
        registry.register(CommandDescriptor::new(Command::new("kui.t"), "Test"), || {});
        let services = ComponentServices::new().with_command_registry(registry);
        assert_eq!(services.command_registry().unwrap().len(), 1);
    }

    #[test]
    fn cloned_services_share_clipboard_state() {
        use crate::app::MemoryClipboardService;
        let services = ComponentServices::new().with_clipboard(MemoryClipboardService::shared());
        let other = services.clone();
        services.clipboard().unwrap().write_text("from a").unwrap();
        assert_eq!(other.clipboard().unwrap().read_text().unwrap(), "from a");
    }

    #[test]
    fn with_announcer_installs_handle() {
        use crate::accessibility::{AnnouncementPriority, Announcer};
        let (announcer, sink) = Announcer::pair();
        let services = ComponentServices::new().with_announcer(announcer);
        services
            .announcer()
            .expect("announcer installed")
            .announce("Saved", AnnouncementPriority::Polite);
        let drained = sink.drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].text, "Saved");
    }

    #[test]
    fn clone_shares_inner_state() {
        let (tx, _rx) = mpsc::channel(4);
        let scheduler = make_scheduler(tx);
        let services = ComponentServices::new().with_scheduler(Arc::clone(&scheduler));
        let cloned = services.clone();
        // Clone shares the same scheduler handle.
        assert!(Arc::ptr_eq(
            services.scheduler().unwrap(),
            cloned.scheduler().unwrap()
        ));
    }
}

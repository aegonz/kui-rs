//! macOS vsync source (V1-D05): `NSView.displayLink`, macOS 14 or later.
//! The deadline grid takes a window whose view link fails.
//!
//! This module and `link_thread::cf_loop` are kui-frame's only code on the
//! objc2 0.6 line, apart from the macOS-version check in `vsync.rs`
//! (`view_link_available`, which uses its `available!` macro, and the test
//! of it). None of it shares a type with winit's 0.5 line: the
//! NSView arrives as the raw pointer inside a borrowed raw-window-handle 0.6
//! `WindowHandle`, and is dereferenced only on the main thread.

pub mod host_time;
mod view_link;

pub use view_link::{DELIVERY, Delivery, ViewDisplayLink};

/// The view link's start and stop bookkeeping.
///
/// Not to be confused with the `link_thread::LinkControl` trait, which the
/// window task drives; the link thread calls `VsyncSource::start` and
/// `stop`, which consult this.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunState {
    running: bool,
}

impl RunState {
    /// Request running or paused, returning the `paused` value to apply.
    ///
    /// `None` when the link is already in that state.
    pub(crate) fn request(&mut self, run: bool) -> Option<bool> {
        if self.running == run {
            return None;
        }
        self.running = run;
        Some(!run)
    }

    /// Whether the link was last asked to run.
    pub(crate) const fn is_running(self) -> bool {
        self.running
    }
}

#[cfg(test)]
mod tests {
    use super::RunState;

    #[test]
    fn a_paused_link_unpauses_once_and_pauses_once() {
        let mut control = RunState::default();
        assert!(!control.is_running());
        assert_eq!(control.request(true), Some(false), "start unpauses");
        assert_eq!(control.request(true), None, "a second start is a no-op");
        assert_eq!(
            control.request(false),
            Some(true),
            "stop after idle slots pauses"
        );
        assert_eq!(control.request(false), None);
        assert_eq!(control.request(true), Some(false), "input restarts it");
        assert!(control.is_running());
    }
}

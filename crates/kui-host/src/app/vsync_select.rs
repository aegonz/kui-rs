//! Pick and build each window's vsync source (V1-D05).
//!
//! The NSView display link first, then CVDisplayLink, then the deadline
//! grid. Every failure is logged and falls through to the next source. A CV
//! source also yields a [`DisplayFollower`], which the window's entry keeps
//! so that its registration follows the window across displays.
//!
//! The choice is made once, when the window is created, and is logged then:
//! at info level, which release builds compile out (kui enables tracing's
//! `release_max_level_warn`), or as a warning when `KUI_FORCE_VSYNC` forced it.
//!
//! A hidden window gets the grid, but a window made hidden and shown before
//! its first frame (as a host shows a window once its surface and frame
//! thread exist) is judged by the show its caller promises (`will_show`):
//! judged by `is_visible` alone it got the grid, and first light's frames
//! were timed by the grid, not the display (F-114). A view's display link
//! made on the hidden window ticks once it shows.

#[cfg(target_os = "macos")]
use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use kui_frame::vsync::{LinkError, VsyncCaps, fallback_after, select_source};
use kui_frame::{DeadlineGrid, LinkSink, VsyncKind, VsyncSource};
use winit::window::Window;

/// A window's vsync source, and the display follower a CV source needs.
pub struct WindowVsync {
    /// The source, for the link thread.
    pub source: Box<dyn VsyncSource>,
    /// `Some` for a CV source only: the view link follows its view, and the
    /// grid has no display.
    pub follower: Option<DisplayFollower>,
}

impl WindowVsync {
    fn plain(source: Box<dyn VsyncSource>) -> Self {
        Self {
            source,
            follower: None,
        }
    }
}

/// Build the vsync source for a freshly created window (main thread only).
///
/// `will_show`: the caller shows the window before its first frame, so it
/// is judged visible even while hidden now (module docs, F-114).
pub fn window_vsync_source(
    window: &Window,
    period: Duration,
    sink: Arc<dyn LinkSink>,
    will_show: bool,
) -> WindowVsync {
    let forced = forced_kind();
    let caps = window_caps(window.is_visible(), will_show, forced);
    let mut next = Some(select_source(caps));
    while let Some(kind) = next {
        match build(kind, window, period, &sink) {
            Ok(vsync) => {
                log_choice(vsync.source.kind(), forced);
                return vsync;
            }
            Err(error) => {
                tracing::warn!(?kind, %error, "vsync source unavailable; trying the fallback");
                next = fallback_after(kind);
            }
        }
    }
    // Unreachable in practice: the chain ends at the grid, which cannot fail.
    WindowVsync::plain(Box::new(DeadlineGrid::new(period, sink)))
}

/// What a window's source is chosen by: it is visible when it is on
/// screen, when winit cannot tell (`None`), or when its caller shows it
/// before its first frame (`will_show`).
fn window_caps(visible: Option<bool>, will_show: bool, forced: Option<VsyncKind>) -> VsyncCaps {
    VsyncCaps {
        forced,
        ..VsyncCaps::detect(will_show || visible.unwrap_or(true))
    }
}

/// Log the source a window got, once per window.
///
/// Under the override it is a warning, so that a run made to measure one
/// source shows in its output which source drove the window.
fn log_choice(kind: VsyncKind, forced: Option<VsyncKind>) {
    if forced.is_some() {
        tracing::warn!(?kind, "vsync source forced by KUI_FORCE_VSYNC");
    } else {
        tracing::info!(?kind, "vsync source selected");
    }
}

fn build(
    kind: VsyncKind,
    window: &Window,
    period: Duration,
    sink: &Arc<dyn LinkSink>,
) -> Result<WindowVsync, LinkError> {
    match kind {
        VsyncKind::DeadlineGrid => Ok(WindowVsync::plain(Box::new(DeadlineGrid::new(
            period,
            Arc::clone(sink),
        )))),
        VsyncKind::ViewDisplayLink => view_link(window, sink).map(WindowVsync::plain),
        VsyncKind::CvDisplayLink => cv_link(window, sink),
    }
}

#[cfg(target_os = "macos")]
fn view_link(window: &Window, sink: &Arc<dyn LinkSink>) -> Result<Box<dyn VsyncSource>, LinkError> {
    use winit::raw_window_handle::HasWindowHandle;

    // The borrowed handle keeps `ns_view` valid for the call; `new` checks
    // that it is AppKit's.
    let handle = window.window_handle().map_err(|_| LinkError::Unsupported)?;
    let link = kui_frame::vsync::macos::ViewDisplayLink::new(handle, Arc::clone(sink))?;
    Ok(Box::new(link))
}

/// The window's display (a `CGDirectDisplayID`), or `None` when winit knows
/// no monitor for it (`Window::current_monitor`) or off macOS. Main thread.
#[cfg(target_os = "macos")]
pub fn current_display(window: &Window) -> Option<u32> {
    use winit::platform::macos::MonitorHandleExtMacOS;

    window.current_monitor().map(|monitor| monitor.native_id())
}

/// Off macOS no display has an id here.
#[cfg(not(target_os = "macos"))]
pub const fn current_display(_window: &Window) -> Option<u32> {
    None
}

#[cfg(target_os = "macos")]
fn cv_link(window: &Window, sink: &Arc<dyn LinkSink>) -> Result<WindowVsync, LinkError> {
    // 0 selects every active display.
    let display_id = current_display(window).unwrap_or(0);
    let link = kui_frame::vsync::macos::CvDisplayLink::new(display_id, Arc::clone(sink))?;
    let follower = DisplayFollower {
        retarget: link.retarget_handle(),
        display_id: Cell::new(display_id),
        refused: Cell::new(None),
    };
    Ok(WindowVsync {
        source: Box::new(link),
        follower: Some(follower),
    })
}

#[cfg(not(target_os = "macos"))]
fn view_link(
    _window: &Window,
    _sink: &Arc<dyn LinkSink>,
) -> Result<Box<dyn VsyncSource>, LinkError> {
    Err(LinkError::Unsupported)
}

#[cfg(not(target_os = "macos"))]
fn cv_link(_window: &Window, _sink: &Arc<dyn LinkSink>) -> Result<WindowVsync, LinkError> {
    Err(LinkError::Unsupported)
}

/// Keeps a CV-driven window's registration on the display it is on.
///
/// The host calls [`DisplayFollower::follow`] from `window_event`, on the
/// main thread. The window's FrameScheduler re-anchors from the new link's
/// next accepted tick, which carries that display's timestamp and period.
/// A mode change on the same display keeps its id, so `follow` does nothing
/// then: the link's ticks carry the new mode's period.
#[cfg(target_os = "macos")]
pub struct DisplayFollower {
    retarget: kui_frame::vsync::macos::CvRetarget,
    display_id: Cell<u32>,
    /// The display whose link could not be made, while the window stays on
    /// it: its warning is logged once, not on every event of a drag.
    refused: Cell<Option<u32>>,
}

/// The display to move to: `current`, unless it is unknown or is `held`.
#[cfg(target_os = "macos")]
fn display_change(current: Option<u32>, held: u32) -> Option<u32> {
    current.filter(|&id| id != held)
}

/// Record that `display_id` refused a link; true the first time in a row.
#[cfg(target_os = "macos")]
fn first_refusal(refused: &Cell<Option<u32>>, display_id: u32) -> bool {
    refused.replace(Some(display_id)) != Some(display_id)
}

/// One display event of a CV window on `current`: move the registration
/// through `retarget` when the window is on a known display other than
/// `held`, and return the refusal to report, if this one is news.
///
/// A refusal is news the first time in a row: a drag sends an event per
/// refresh, and each one tries again. Coming back to the held display, or
/// to none, and a move that succeeds each make the next refusal news.
#[cfg(target_os = "macos")]
fn follow_display(
    current: Option<u32>,
    held: &Cell<u32>,
    refused: &Cell<Option<u32>>,
    retarget: impl FnOnce(u32) -> Result<(), LinkError>,
) -> Option<(u32, LinkError)> {
    let Some(display_id) = display_change(current, held.get()) else {
        refused.set(None);
        return None;
    };
    match retarget(display_id) {
        Ok(()) => {
            held.set(display_id);
            refused.set(None);
            None
        }
        Err(error) => first_refusal(refused, display_id).then_some((display_id, error)),
    }
}

#[cfg(target_os = "macos")]
impl DisplayFollower {
    /// Re-read the window's display, and move the registration if it changed.
    ///
    /// A window on no known monitor (minimized) keeps its display. A display
    /// whose link cannot be made keeps the old display's pacing, with one
    /// warning; every later event tries again, so a display that starts to
    /// accept is still picked up.
    pub fn follow(&self, window: &Window) {
        let refusal = follow_display(
            current_display(window),
            &self.display_id,
            &self.refused,
            |display_id| self.retarget.retarget(display_id),
        );
        if let Some((display_id, error)) = refusal {
            tracing::warn!(display_id, %error, "CV link not moved to the window's new display");
        }
    }
}

/// No CVDisplayLink off macOS, so no follower is ever built.
#[cfg(not(target_os = "macos"))]
pub enum DisplayFollower {}

#[cfg(not(target_os = "macos"))]
impl DisplayFollower {
    pub fn follow(&self, _window: &Window) {
        match *self {}
    }
}

/// `KUI_FORCE_VSYNC=view|cv|grid`, for the owner's A/B and fallback checks.
/// An unrecognised value is ignored with a warning.
#[cfg(feature = "devtools")]
fn forced_kind() -> Option<VsyncKind> {
    let value = std::env::var("KUI_FORCE_VSYNC").ok()?;
    let forced = parse_forced(Some(&value));
    if forced.is_none() {
        tracing::warn!(%value, "KUI_FORCE_VSYNC must be `view`, `cv` or `grid`; ignoring it");
    }
    forced
}

#[cfg(not(feature = "devtools"))]
const fn forced_kind() -> Option<VsyncKind> {
    None
}

#[cfg(any(test, feature = "devtools"))]
fn parse_forced(value: Option<&str>) -> Option<VsyncKind> {
    match value? {
        "view" => Some(VsyncKind::ViewDisplayLink),
        "cv" => Some(VsyncKind::CvDisplayLink),
        "grid" => Some(VsyncKind::DeadlineGrid),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use kui_frame::VsyncKind;

    use super::parse_forced;

    #[test]
    fn the_override_names_each_source() {
        assert_eq!(parse_forced(Some("view")), Some(VsyncKind::ViewDisplayLink));
        assert_eq!(parse_forced(Some("cv")), Some(VsyncKind::CvDisplayLink));
        assert_eq!(parse_forced(Some("grid")), Some(VsyncKind::DeadlineGrid));
        assert_eq!(parse_forced(Some("fast")), None);
        assert_eq!(parse_forced(Some("CV")), None, "the names are exact");
        assert_eq!(parse_forced(None), None);
    }

    /// F-114: a window made hidden and shown before its first frame gets
    /// the platform's display link, as a visible one does; only a window
    /// that stays hidden gets the grid. The override still wins.
    #[test]
    fn a_window_shown_before_its_first_frame_gets_a_display_link() {
        use kui_frame::vsync::{VsyncCaps, select_source};

        use super::window_caps;

        let linked = select_source(VsyncCaps::detect(true));
        if cfg!(target_os = "macos") {
            assert_ne!(linked, VsyncKind::DeadlineGrid, "macOS has a link");
        }
        let shown = window_caps(Some(false), true, None);
        assert!(shown.visible);
        assert_eq!(select_source(shown), linked);
        assert_eq!(
            select_source(window_caps(Some(false), false, None)),
            VsyncKind::DeadlineGrid,
            "a window that stays hidden"
        );
        assert_eq!(select_source(window_caps(None, false, None)), linked);
        assert_eq!(
            select_source(window_caps(
                Some(false),
                true,
                Some(VsyncKind::DeadlineGrid)
            )),
            VsyncKind::DeadlineGrid
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_known_display_other_than_the_held_one_is_a_change() {
        use super::display_change;

        assert_eq!(display_change(Some(2), 1), Some(2));
        assert_eq!(display_change(Some(1), 1), None, "still on its display");
        assert_eq!(display_change(None, 1), None, "on no known monitor");
    }

    /// A drag across a display whose link cannot be made sends a Moved or a
    /// Resized event per refresh, and each one retries the move.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refusing_display_is_reported_once_per_stay() {
        use std::cell::Cell;

        use super::first_refusal;

        let refused = Cell::new(None);
        assert!(first_refusal(&refused, 2), "the first refusal is news");
        assert!(!first_refusal(&refused, 2), "the same display again is not");
        assert!(!first_refusal(&refused, 2));
        assert!(first_refusal(&refused, 3), "another display is");
        assert!(
            first_refusal(&refused, 2),
            "and so is the first one after it"
        );
    }

    /// The follower's step, display event by display event: one warning per
    /// stay on a refusing display, and a held display that changes only on
    /// a move that succeeds.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_follower_reports_each_stay_on_a_refusing_display_once() {
        use std::cell::Cell;

        use kui_frame::vsync::LinkError;

        use super::follow_display;

        const A: u32 = 1;
        const B: u32 = 2;
        const C: u32 = 3;
        let held = Cell::new(A);
        let refused = Cell::new(None);
        // The display a warning names, if any, for an event on `current`
        // whose move the display accepts or refuses.
        let event = |current: u32, accepts: bool| {
            follow_display(Some(current), &held, &refused, |_| {
                if accepts {
                    Ok(())
                } else {
                    Err(LinkError::CreateFailed(-1))
                }
            })
            .map(|(display_id, _)| display_id)
        };
        assert_eq!(event(B, false), Some(B), "the first refusal is reported");
        assert_eq!(event(B, false), None, "the same stay is not");
        assert_eq!(held.get(), A, "a refused move keeps the held display");
        assert_eq!(event(A, false), None, "back on the held display, no move");
        assert_eq!(event(B, false), Some(B), "a new stay on B is reported");
        assert_eq!(event(C, true), None);
        assert_eq!(held.get(), C, "a move that succeeds is held");
        assert_eq!(
            event(B, false),
            Some(B),
            "B refuses again after a successful move"
        );
        assert_eq!(event(C, false), None, "back on the held display, no move");
        assert_eq!(
            follow_display(None, &held, &refused, |_| Ok(())),
            None,
            "on no known monitor, nothing moves"
        );
        assert_eq!(held.get(), C);
    }
}

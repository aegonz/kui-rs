//! Pick and build each window's vsync source (V1-D05).
//!
//! The NSView display link (macOS 14 or later), else the deadline grid. A
//! failure is logged and falls through to the grid.
//!
//! The choice is made once, when the window is created, and is logged then:
//! at info level, which release builds compile out (kui enables tracing's
//! `release_max_level_warn`), or as a warning when `KUI_FORCE_VSYNC` forced it.
//!
//! A hidden window gets the grid, but a window made hidden and shown before
//! its first frame (as a host shows a window once its surface and frame
//! thread exist) is judged by the show its caller promises (`will_show`):
//! judged by `is_visible` alone it got the grid, and first light's frames
//! were timed by the grid, not the display. A view's display link
//! made on the hidden window ticks once it shows.

use std::sync::Arc;
use std::time::Duration;

use kui_frame::vsync::{LinkError, VsyncCaps, fallback_after, select_source};
use kui_frame::{DeadlineGrid, LinkSink, VsyncKind, VsyncSource};
use winit::window::Window;

/// Build the vsync source for a freshly created window (main thread only).
///
/// `will_show`: the caller shows the window before its first frame, so it
/// is judged visible even while hidden now (module docs). The view link
/// follows its view across displays, so the window's source needs no
/// display bookkeeping.
pub fn window_vsync_source(
    window: &Window,
    period: Duration,
    sink: Arc<dyn LinkSink>,
    will_show: bool,
) -> Box<dyn VsyncSource> {
    let forced = forced_kind();
    let caps = window_caps(window.is_visible(), will_show, forced);
    let mut next = Some(select_source(caps));
    while let Some(kind) = next {
        match build(kind, window, period, &sink) {
            Ok(source) => {
                log_choice(source.kind(), forced);
                return source;
            }
            Err(error) => {
                tracing::warn!(?kind, %error, "vsync source unavailable; trying the fallback");
                next = fallback_after(kind);
            }
        }
    }
    // Unreachable in practice: the chain ends at the grid, which cannot fail.
    Box::new(DeadlineGrid::new(period, sink))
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
) -> Result<Box<dyn VsyncSource>, LinkError> {
    match kind {
        VsyncKind::DeadlineGrid => Ok(Box::new(DeadlineGrid::new(period, Arc::clone(sink)))),
        VsyncKind::ViewDisplayLink => view_link(window, sink),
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

#[cfg(not(target_os = "macos"))]
fn view_link(
    _window: &Window,
    _sink: &Arc<dyn LinkSink>,
) -> Result<Box<dyn VsyncSource>, LinkError> {
    Err(LinkError::Unsupported)
}

/// `KUI_FORCE_VSYNC=view|grid`, for the owner's A/B and fallback checks.
/// An unrecognised value is ignored with a warning.
#[cfg(feature = "devtools")]
fn forced_kind() -> Option<VsyncKind> {
    let value = std::env::var("KUI_FORCE_VSYNC").ok()?;
    let forced = parse_forced(Some(&value));
    if forced.is_none() {
        tracing::warn!(%value, "KUI_FORCE_VSYNC must be `view` or `grid`; ignoring it");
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
        assert_eq!(parse_forced(Some("grid")), Some(VsyncKind::DeadlineGrid));
        assert_eq!(parse_forced(Some("cv")), None, "no CVDisplayLink");
        assert_eq!(parse_forced(Some("fast")), None);
        assert_eq!(parse_forced(Some("VIEW")), None, "the names are exact");
        assert_eq!(parse_forced(None), None);
    }

    /// A window made hidden and shown before its first frame gets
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
}

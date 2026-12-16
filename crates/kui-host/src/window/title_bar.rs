//! The window's title-bar area as KUI draws it: a drag on its empty space
//! moves the window, and a double-click there does what the user's
//! title-bar setting says.
//!
//! **Moving the window** ([`DragWindow`](kui_types::host::DragWindow)).
//! The node that owns the empty space asks once its press has travelled
//! far enough to be a drag (so a double-click can still be told apart).
//! On the main thread the host takes the window's kept mouse-down (the
//! text view keeps the last primary mouse-down while its button is held)
//! and hands it to AppKit's `performWindowDragWithEvent:`, which moves
//! the window from where the press began: the whole gesture, with no lag
//! behind the pointer. The window server then owns the press until the
//! button comes up, so the window hears the pointer taken (KUI's
//! `Input::Cancel`), which ends the press there.
//!
//! The host first checks, in order ([`drag_refusal`]), that a press is
//! kept, that the primary button is still down ([`button_still_down`]; a
//! quick flick can end before the request runs, and a drag started then
//! would stick to the pointer), and that the window can move (not full
//! screen, `isMovable`). When one fails it does nothing, logs which at
//! debug level, and the press ends by its own button-up.
//!
//! The request does not name its press: a release and a new press (on a
//! button, say) that both reach the main thread before the request would
//! move the window from the new press. That takes the UI thread a frame or
//! more behind the pointer, mid-gesture (F-950).
//!
//! **The double-click** ([`TitleBarAction`](kui_types::host::TitleBarAction)).
//! The setting is the global default `AppleActionOnDoubleClick`, read when
//! the double-click comes ([`DoubleClick::of`]).

/// What a double-click on the title does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoubleClick {
    /// Zoom the window, as its green button with Option does.
    Zoom,
    /// Minimise it to the Dock.
    Minimise,
    /// Nothing.
    Nothing,
}

/// What the window allows now: a full-screen window allows neither.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowAllows {
    /// It can be zoomed: it is resizable.
    pub zoom: bool,
    /// It can be minimised.
    pub minimise: bool,
}

impl DoubleClick {
    /// The action for `setting`, the value of `AppleActionOnDoubleClick`
    /// (`None` when unset), on a window that `allows` it.
    ///
    /// `"Minimize"` minimises and `"None"` does nothing. Every other value
    /// zooms: `"Maximize"`, no value (the default), and a value this
    /// version does not know, such as a newer system's `"Fill"`. An action
    /// the window does not allow is nothing.
    #[must_use]
    pub fn of(setting: Option<&str>, allows: WindowAllows) -> Self {
        let wanted = match setting {
            Some("Minimize") => Self::Minimise,
            Some("None") => Self::Nothing,
            _ => Self::Zoom,
        };
        match wanted {
            Self::Zoom if allows.zoom => Self::Zoom,
            Self::Minimise if allows.minimise => Self::Minimise,
            _ => Self::Nothing,
        }
    }
}

/// The check a window drag failed ([`drag_refusal`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragRefusal {
    /// No primary press is kept: none came, or it ended or was used up.
    NoKeptPress,
    /// The primary button is up: the press ended before the request ran.
    ButtonUp,
    /// No AppKit window to move: off the main thread, or gone.
    NoWindow,
    /// The window cannot move: it is full screen, or not movable.
    NotMovable,
}

/// The first check a window drag fails, in the host's order, or `None`
/// when the press may be handed over.
///
/// The checks: a press is `kept`, the primary button is down in `pressed`
/// ([`button_still_down`]), and the window is `movable` (`None`: no AppKit
/// window; `Some(false)`: full screen or not movable).
#[must_use]
pub const fn drag_refusal(
    kept: bool,
    pressed: usize,
    movable: Option<bool>,
) -> Option<DragRefusal> {
    if !kept {
        Some(DragRefusal::NoKeptPress)
    } else if !button_still_down(pressed) {
        Some(DragRefusal::ButtonUp)
    } else {
        match movable {
            None => Some(DragRefusal::NoWindow),
            Some(false) => Some(DragRefusal::NotMovable),
            Some(true) => None,
        }
    }
}

/// Whether the primary button is down in `pressed`, AppKit's
/// `pressedMouseButtons` (bit 0 the primary button).
#[must_use]
pub const fn button_still_down(pressed: usize) -> bool {
    pressed & 1 != 0
}

#[cfg(target_os = "macos")]
pub use macos::{drag_window, title_bar_action};

#[cfg(target_os = "macos")]
mod macos {
    use objc2_app_kit_03::{NSEvent, NSWindowStyleMask};
    use objc2_foundation_03::{NSUserDefaults, ns_string};

    use super::{DoubleClick, WindowAllows, drag_refusal};
    use crate::ns_string::utf8_of;
    use crate::window::placement::ns_window;
    use crate::window::text_view::TextView;

    /// Hand the press in progress on `window` to AppKit's window drag, and
    /// say whether it was handed over. Main thread; `false` off it.
    ///
    /// The press is `text`'s kept mouse-down, handed over while the primary
    /// button is still down and the window can move (not full screen,
    /// `isMovable`): [`drag_refusal`]'s checks, the one that fails logged
    /// at debug level. Once handed over, AppKit owns the press (it returns
    /// nothing to say otherwise): the window should hear the pointer taken.
    /// The kept press is used up either way.
    ///
    /// The request does not name its press: a release and a new press
    /// (on a button, say) that both reach the main thread before the
    /// request would move the window from the new press. That takes the UI
    /// thread a frame or more behind the pointer, mid-gesture (F-950).
    pub fn drag_window(window: &winit::window::Window, text: Option<&TextView>) -> bool {
        let down = text.and_then(TextView::take_kept_down);
        let ns = ns_window(window);
        let movable = ns
            .as_ref()
            .map(|ns| !ns.styleMask().contains(NSWindowStyleMask::FullScreen) && ns.isMovable());
        let pressed = NSEvent::pressedMouseButtons();
        if let Some(refusal) = drag_refusal(down.is_some(), pressed, movable) {
            tracing::debug!(?refusal, "a window drag was refused");
            return false;
        }
        let (Some(down), Some(ns)) = (down, ns) else {
            return false;
        };
        ns.performWindowDragWithEvent(&down);
        true
    }

    /// Do the user's title-bar double-click action on `window`
    /// ([`DoubleClick::of`]). Main thread; nothing off it.
    pub fn title_bar_action(window: &winit::window::Window) {
        let Some(ns) = ns_window(window) else {
            return;
        };
        let mask = ns.styleMask();
        let windowed = !mask.contains(NSWindowStyleMask::FullScreen);
        let allows = WindowAllows {
            zoom: windowed && mask.contains(NSWindowStyleMask::Resizable),
            minimise: windowed && mask.contains(NSWindowStyleMask::Miniaturizable),
        };
        let setting = NSUserDefaults::standardUserDefaults()
            .stringForKey(ns_string!("AppleActionOnDoubleClick"));
        let action = setting
            .as_deref()
            .and_then(|value| utf8_of(value, |value| DoubleClick::of(Some(value), allows)))
            .unwrap_or_else(|| DoubleClick::of(None, allows));
        match action {
            DoubleClick::Zoom => ns.zoom(None),
            DoubleClick::Minimise => ns.miniaturize(None),
            DoubleClick::Nothing => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: WindowAllows = WindowAllows {
        zoom: true,
        minimise: true,
    };

    /// Each setting's action; an unknown or missing one zooms, never
    /// minimises.
    #[test]
    fn each_setting_and_an_unknown_one() {
        assert_eq!(DoubleClick::of(Some("Maximize"), BOTH), DoubleClick::Zoom);
        assert_eq!(
            DoubleClick::of(Some("Minimize"), BOTH),
            DoubleClick::Minimise
        );
        assert_eq!(DoubleClick::of(Some("None"), BOTH), DoubleClick::Nothing);
        assert_eq!(DoubleClick::of(None, BOTH), DoubleClick::Zoom, "unset");
        for unknown in ["Fill", "minimize", ""] {
            assert_eq!(
                DoubleClick::of(Some(unknown), BOTH),
                DoubleClick::Zoom,
                "{unknown:?}"
            );
        }
    }

    /// A window that cannot be resized does not zoom, one that cannot be
    /// minimised does not minimise, and a full-screen one (neither) does
    /// nothing.
    #[test]
    fn a_window_that_cannot_does_nothing() {
        let fixed = WindowAllows {
            zoom: false,
            minimise: true,
        };
        assert_eq!(
            DoubleClick::of(Some("Maximize"), fixed),
            DoubleClick::Nothing
        );
        assert_eq!(DoubleClick::of(Some("Fill"), fixed), DoubleClick::Nothing);
        assert_eq!(
            DoubleClick::of(Some("Minimize"), fixed),
            DoubleClick::Minimise
        );
        let kept = WindowAllows {
            zoom: true,
            minimise: false,
        };
        assert_eq!(
            DoubleClick::of(Some("Minimize"), kept),
            DoubleClick::Nothing
        );
        let full = WindowAllows::default();
        for setting in [None, Some("Maximize"), Some("Minimize"), Some("None")] {
            assert_eq!(DoubleClick::of(setting, full), DoubleClick::Nothing);
        }
    }

    /// A drag is handed over only with a press kept, the primary button
    /// down and the window movable; otherwise the first check that fails,
    /// in that order, names the refusal.
    #[test]
    fn a_drag_names_the_first_check_it_fails() {
        let down = 0b1;
        assert_eq!(drag_refusal(true, down, Some(true)), None, "handed over");
        assert_eq!(
            drag_refusal(false, down, Some(true)),
            Some(DragRefusal::NoKeptPress)
        );
        assert_eq!(
            drag_refusal(true, 0, Some(true)),
            Some(DragRefusal::ButtonUp),
            "released before the request ran"
        );
        assert_eq!(
            drag_refusal(true, 0b10, Some(true)),
            Some(DragRefusal::ButtonUp),
            "only the secondary"
        );
        assert_eq!(drag_refusal(true, down, None), Some(DragRefusal::NoWindow));
        assert_eq!(
            drag_refusal(true, down, Some(false)),
            Some(DragRefusal::NotMovable),
            "full screen or not movable"
        );
        assert_eq!(
            drag_refusal(false, 0, None),
            Some(DragRefusal::NoKeptPress),
            "the first that fails"
        );
        assert_eq!(
            drag_refusal(true, 0, Some(false)),
            Some(DragRefusal::ButtonUp),
            "the button before the window"
        );
    }

    /// The drag starts only with the primary button down: a press already
    /// released by the time the request runs starts none.
    #[test]
    fn the_drag_needs_the_button_still_down() {
        assert!(button_still_down(0b1));
        assert!(button_still_down(0b101), "the primary with others");
        assert!(!button_still_down(0), "released");
        assert!(!button_still_down(0b10), "only the secondary");
    }
}

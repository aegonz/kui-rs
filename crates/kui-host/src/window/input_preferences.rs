//! The operating system's input settings a window's handlers follow
//! (F-928): today the scroll bar's track-click choice.
//!
//! The app reads them as the window opens and again after the first press
//! each time it becomes key: the settings change in System Settings, which
//! takes the key window from the app, so a window that becomes key again
//! reads what changed there, and its first press reads what the core had.
//! A change made while the window stays key (a `defaults write` from a
//! script) is read after the first press at its next key gain.

/// The OS input settings a window's handlers read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct InputPreferences {
    /// Whether a click on a scroll bar's track jumps there: macOS's "Click
    /// in the scroll bar to: Jump to the spot that's clicked" (the global
    /// default `AppleScrollerPagingBehavior`). Off, as by default, the click
    /// pages toward the pointer; Option swaps the two either way.
    pub scroll_track_jumps: bool,
}

impl InputPreferences {
    /// Read them now: on macOS from the user's defaults (thread-safe; a
    /// lookup along the defaults' search list, which may wait on its lock
    /// or, just after a change, ask the preferences daemon: about half a
    /// millisecond, so the app reads it only at a window's open and after
    /// the first press at a key gain, never on a frame or ahead of a
    /// press); elsewhere the
    /// defaults (all off).
    #[must_use]
    pub fn read() -> Self {
        Self {
            scroll_track_jumps: scroll_track_jumps(),
        }
    }
}

/// The track-click choice from the user's global defaults; `false` when
/// unset, as on a Mac that never changed it.
fn scroll_track_jumps() -> bool {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation_03::{NSUserDefaults, ns_string};
        NSUserDefaults::standardUserDefaults().boolForKey(ns_string!("AppleScrollerPagingBehavior"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The read answers with no window and no app (the defaults' cache is
    /// thread-safe), and agrees with itself.
    #[test]
    fn the_read_is_headless_safe() {
        assert_eq!(InputPreferences::read(), InputPreferences::read());
        assert!(
            !InputPreferences::default().scroll_track_jumps,
            "pages by default"
        );
    }
}

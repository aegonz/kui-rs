//! The operating system's input settings a window's handlers follow: the
//! scroll bar's track-click choice (F-928) and Full Keyboard Access
//! (B-pop2).
//!
//! The app reads them as the window opens and again after the first press
//! each time it becomes key: the settings change in System Settings, which
//! takes the key window from the app, so a window that becomes key again
//! reads what changed there, and its first press reads what the core had.
//! Full Keyboard Access is read again after each Tab key-down is sent:
//! Control-F7 turns it on or off while the app stays key, and the first Tab
//! after a toggle moves the focus as the core had it. Any other change made
//! while the window stays key (a `defaults write` from a script) is read
//! after the first press at its next key gain.

/// The OS input settings a window's handlers read. The default is what a
/// window starts with (kui-core's own), so a read equal to it changes
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InputPreferences {
    /// Whether a click on a scroll bar's track jumps there: macOS's "Click
    /// in the scroll bar to: Jump to the spot that's clicked" (the global
    /// default `AppleScrollerPagingBehavior`). Off, as by default, the click
    /// pages toward the pointer; Option swaps the two either way.
    pub scroll_track_jumps: bool,
    /// Whether Tab reaches every control, buttons too: macOS's Full
    /// Keyboard Access ("Keyboard navigation" in System Settings, toggled by
    /// Control-F7). Off, as by default on a Mac, Tab passes the controls
    /// that are Tab stops only with it (kui-core's `NodeFlags::TAB_CONTROL`)
    /// and stops at fields and lists. A window starts with it on.
    pub full_keyboard_access: bool,
}

impl Default for InputPreferences {
    fn default() -> Self {
        Self {
            scroll_track_jumps: false,
            full_keyboard_access: true,
        }
    }
}

impl InputPreferences {
    /// Read them now: on macOS the track-click choice from the user's
    /// defaults (thread-safe; a lookup along the defaults' search list,
    /// which may wait on its lock or, just after a change, ask the
    /// preferences daemon: about half a millisecond) and Full Keyboard
    /// Access from the app, on the main thread (one property read; off the
    /// main thread it reads as the default), so the app reads them only at a
    /// window's open and after a press, never on a frame or ahead of a
    /// press; elsewhere the defaults.
    #[must_use]
    pub fn read() -> Self {
        Self {
            scroll_track_jumps: scroll_track_jumps(),
            full_keyboard_access: full_keyboard_access(),
        }
    }

    /// These settings with Full Keyboard Access read again now, the rest
    /// kept: one property read, for a Tab's key-down, which needs no
    /// defaults lookup.
    #[must_use]
    pub fn reread_full_keyboard_access(self) -> Self {
        Self {
            full_keyboard_access: full_keyboard_access(),
            ..self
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

/// Full Keyboard Access from the app (`isFullKeyboardAccessEnabled`); the
/// default (on) off the main thread and off macOS.
fn full_keyboard_access() -> bool {
    #[cfg(target_os = "macos")]
    {
        use objc2_06::MainThreadMarker;
        use objc2_app_kit_03::NSApplication;
        MainThreadMarker::new().map_or(InputPreferences::default().full_keyboard_access, |mtm| {
            NSApplication::sharedApplication(mtm).isFullKeyboardAccessEnabled()
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        InputPreferences::default().full_keyboard_access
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
            InputPreferences::default().full_keyboard_access,
            "a window starts with Full Keyboard Access on, as kui-core does"
        );
        assert!(
            !InputPreferences::default().scroll_track_jumps,
            "pages by default"
        );
    }

    /// A Tab's re-read takes Full Keyboard Access anew (the default, off
    /// the main thread) and keeps the rest as it was.
    #[test]
    fn a_tabs_reread_takes_keyboard_access_alone() {
        let before = InputPreferences {
            scroll_track_jumps: true,
            full_keyboard_access: false,
        };
        let after = std::thread::spawn(move || before.reread_full_keyboard_access())
            .join()
            .unwrap();
        assert_eq!(
            after,
            InputPreferences {
                scroll_track_jumps: true,
                full_keyboard_access: true,
            }
        );
    }

    /// Off the main thread (a test's own thread) Full Keyboard Access reads
    /// as the default, never off: the app's property is main-thread only.
    #[test]
    fn full_keyboard_access_reads_on_off_the_main_thread() {
        assert!(
            std::thread::spawn(|| InputPreferences::read().full_keyboard_access)
                .join()
                .unwrap()
        );
    }
}

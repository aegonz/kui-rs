//! The operating system's input settings a window's handlers follow: the
//! scroll bar's track-click choice (F-928) and Full Keyboard Access
//! (B-pop2).
//!
//! The app reads both once as the window opens. After that the track-click
//! choice arrives by key-value observing ([`ScrollTrackJumpsObserver`],
//! F-978), with no read at a key gain or a press: a change by another
//! process's `defaults write` reaches the window a few milliseconds later
//! (tested). System Settings writes the same global default and is expected
//! to arrive the same way; that is not yet confirmed on a Mac. Full
//! Keyboard Access is read again after each Tab key-down is sent:
//! Control-F7 turns it on or off while the app stays key, and the first
//! Tab after a toggle moves the focus as the core had it. A change made in
//! System Settings is taken at the next Tab.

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
    /// main thread it reads as the default). Off macOS it returns the
    /// defaults. The app reads them only as a window opens.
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

/// The global default behind [`InputPreferences::scroll_track_jumps`], one
/// name for the read and the observer.
#[cfg(target_os = "macos")]
fn scroll_track_jumps_key() -> &'static objc2_foundation_03::NSString {
    objc2_foundation_03::ns_string!("AppleScrollerPagingBehavior")
}

/// The track-click choice from the user's global defaults; `false` when
/// unset, as on a Mac that never changed it.
fn scroll_track_jumps() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_foundation_03::NSUserDefaults::standardUserDefaults()
            .boolForKey(scroll_track_jumps_key())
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

/// Follows the scroll bar's track-click choice as it changes (F-978).
///
/// It key-value observes the user's defaults: `on_change` is called with
/// the new choice each time it changes, in another process (a `defaults
/// write`, tested) or in this one. A change made in System Settings writes
/// the same global default and is expected to call it too; that is not yet
/// confirmed on a Mac. Dropping it stops the observing.
///
/// The callback runs on the thread that made the change: for another
/// process's change, the main thread, through its run loop, a few
/// milliseconds after the write. It takes the new value from the change
/// Foundation hands it, so it reads no defaults and allocates nothing of its
/// own; Foundation builds the change, once per real change. Made and dropped
/// on the main thread only (not `Send`), so the drop cannot overlap a
/// callback for another process's change; a write of the key by this
/// process on another thread, during the drop, is not covered (KUI never
/// writes it). `on_change` must not panic: it runs inside Foundation's
/// callback. Foundation's own work for each change in the global domain,
/// by any process, is not measured.
#[derive(Debug)]
pub struct ScrollTrackJumpsObserver {
    #[cfg(target_os = "macos")]
    observer: objc2_06::rc::Retained<observe::BoolDefaultObserver>,
    /// Main thread only.
    _main_thread: std::marker::PhantomData<*const ()>,
}

impl ScrollTrackJumpsObserver {
    /// Start following the track-click choice, calling `on_change` with
    /// each new value. `None` off the main thread and off macOS.
    #[must_use]
    pub fn new(on_change: impl Fn(bool) + Send + Sync + 'static) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            Self::observe(scroll_track_jumps_key(), Box::new(on_change))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = on_change;
            None
        }
    }

    /// The same observer on another boolean default, `key`: a test's own
    /// key, so no test writes the user's real setting. `None` off the main
    /// thread and off macOS.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    #[must_use]
    pub fn for_key_testing(
        key: &str,
        on_change: impl Fn(bool) + Send + Sync + 'static,
    ) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            Self::observe(
                &objc2_foundation_03::NSString::from_str(key),
                Box::new(on_change),
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (key, on_change);
            None
        }
    }

    #[cfg(target_os = "macos")]
    fn observe(
        key: &objc2_foundation_03::NSString,
        on_change: Box<dyn Fn(bool) + Send + Sync>,
    ) -> Option<Self> {
        objc2_06::MainThreadMarker::new()?;
        Some(Self {
            observer: observe::BoolDefaultObserver::new(key, on_change),
            _main_thread: std::marker::PhantomData,
        })
    }
}

#[cfg(target_os = "macos")]
impl Drop for ScrollTrackJumpsObserver {
    fn drop(&mut self) {
        self.observer.stop();
    }
}

/// The key-value observer behind [`ScrollTrackJumpsObserver`].
#[cfg(target_os = "macos")]
mod observe {
    use std::ffi::c_void;

    use objc2_06::rc::Retained;
    use objc2_06::runtime::{AnyClass, AnyObject, NSObject};
    use objc2_06::{AnyThread, ClassType, DefinedClass, define_class, msg_send};
    use objc2_foundation_03::{
        NSCopying, NSDictionary, NSKeyValueChangeKey, NSKeyValueChangeNewKey,
        NSKeyValueObservingOptions, NSNumber, NSObjectNSKeyValueObserverRegistration, NSString,
        NSUserDefaults,
    };

    pub(super) struct Ivars {
        /// The default observed.
        key: Retained<NSString>,
        /// Called with each new value.
        on_change: Box<dyn Fn(bool) + Send + Sync>,
    }

    define_class!(
        /// Calls its closure with a boolean default's new value, as
        /// key-value observing reports it on the user's defaults.
        //
        // SAFETY:
        // - NSObject has no subclassing requirements this breaks: the class
        //   forwards key-value notifications it did not register to super.
        // - `Drop` is not implemented: the owner unregisters it (`stop`)
        //   before letting it go.
        // - The observing method may run on any thread (the one that made
        //   the change); it reads only the ivars, an immutable string and a
        //   `Send + Sync` closure.
        #[unsafe(super(NSObject))]
        #[name = "KuiBoolDefaultObserver"]
        #[ivars = Ivars]
        pub(super) struct BoolDefaultObserver;

        impl BoolDefaultObserver {
            #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
            fn observe_value(
                &self,
                key_path: Option<&NSString>,
                object: Option<&AnyObject>,
                change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
                context: *mut c_void,
            ) {
                if context != Self::context() {
                    // SAFETY: the superclass's own method, with its signature.
                    return unsafe {
                        msg_send![
                            super(self),
                            observeValueForKeyPath: key_path,
                            ofObject: object,
                            change: change,
                            context: context,
                        ]
                    };
                }
                (self.ivars().on_change)(new_value(change));
            }
        }
    );

    impl std::fmt::Debug for BoolDefaultObserver {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("BoolDefaultObserver")
                .field("key", &self.ivars().key)
                .finish_non_exhaustive()
        }
    }

    impl BoolDefaultObserver {
        /// An observer of `key` on the user's defaults, registered, calling
        /// `on_change` with each new value.
        pub(super) fn new(
            key: &NSString,
            on_change: Box<dyn Fn(bool) + Send + Sync>,
        ) -> Retained<Self> {
            let this = Self::alloc().set_ivars(Ivars {
                key: key.copy(),
                on_change,
            });
            // SAFETY: NSObject's initializer on a fresh allocation.
            let this: Retained<Self> = unsafe { msg_send![super(this), init] };
            // `New` only: the window's open reads the starting value.
            // SAFETY: `stop`, which the owner's drop calls, unregisters it
            // before the last reference goes.
            unsafe {
                NSUserDefaults::standardUserDefaults().addObserver_forKeyPath_options_context(
                    &this,
                    &this.ivars().key,
                    NSKeyValueObservingOptions::New,
                    Self::context(),
                );
            }
            this
        }

        /// Unregister: no call comes after this returns, for a change made
        /// on this thread or from another process.
        pub(super) fn stop(&self) {
            // SAFETY: `new` registered this observer for this key and
            // context, and `stop` runs once, from the owner's drop.
            unsafe {
                NSUserDefaults::standardUserDefaults().removeObserver_forKeyPath_context(
                    self,
                    &self.ivars().key,
                    Self::context(),
                );
            }
        }

        /// Tells this class's notifications from its superclass's.
        fn context() -> *mut c_void {
            std::ptr::from_ref::<AnyClass>(Self::class())
                .cast_mut()
                .cast()
        }
    }

    /// The new value in a key-value change: a number's or a string's
    /// boolean value, as `boolForKey:` reads the usual spellings (YES, NO,
    /// true, false, 1, 0); `false` for a removed key (`NSNull`, or no
    /// value), the unset meaning, and for any other type.
    fn new_value(change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>) -> bool {
        // SAFETY: a framework-provided constant.
        let key = unsafe { NSKeyValueChangeNewKey };
        let Some(new) = change.and_then(|change| change.objectForKey(key)) else {
            return false;
        };
        match new.downcast::<NSNumber>() {
            Ok(number) => number.boolValue(),
            Err(new) => new
                .downcast::<NSString>()
                .is_ok_and(|text| text.boolValue()),
        }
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

    /// Off the main thread (a test's own thread) no observer is made: it
    /// is made and dropped on the main thread only, and nothing is
    /// registered.
    #[test]
    fn no_observer_off_the_main_thread() {
        assert!(
            std::thread::spawn(|| ScrollTrackJumpsObserver::new(|_| {}).is_none())
                .join()
                .unwrap()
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

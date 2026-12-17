//! The app going to the background: it resigns active, or it hides; and
//! the app's active state ([`ActiveWatch`], [`app_active`]).
//!
//! [`BackgroundWatch`] observes AppKit's `NSApplicationDidResignActiveNotification`
//! (another app became active: the app switcher, a click on another app,
//! an app on another space) and `NSApplicationDidHideNotification` (the
//! app was hidden, by its own Hide or another app's Hide Others, active or
//! not), and calls one function for each. kui-app starts the stores'
//! pending saves there, so a force quit or App Nap after the switch loses
//! nothing that was waiting for its quiet period.
//!
//! A window losing the keyboard is not one of them: a sheet, a panel, or
//! another of the app's windows taking it leaves the app active.
//!
//! [`ActiveWatch`] observes `NSApplicationWillResignActiveNotification` and
//! `NSApplicationDidBecomeActiveNotification`, and calls one function with
//! the app's new state: kui-app hands it to the window, whose tooltips
//! open only while the app is active, as AppKit's do
//! (`NSWindow.allowsToolTipsWhenApplicationIsInactive` is NO).
//!
//! The order AppKit posts in (macOS 27, checked in a window on
//! 2026-12-17):
//! - another app activates: will-resign, the key window's did-resign-key,
//!   did-resign, within a millisecond. The watch takes the resign as
//!   announced, so kui-app, which reads the state as it hands on each
//!   window event, sends it before the blur: the window knows the app is
//!   going before the blur's dispatch. Nothing cancels a resign once
//!   announced.
//! - the app hides (its own Hide): the key window's did-resign-key and
//!   did-hide come first, and the will-resign some milliseconds later.
//!   The blur goes first there, in a window no longer on screen.
//! - the app activates: will-become, the key window's did-become-key,
//!   did-become-active. The watch takes the last, when `isActive` is
//!   true: so a window that reads [`app_active`] as it opens, after it
//!   installs its watch, misses no activation between the two. Its gain of
//!   key comes a moment before the state.
//!
//! **Thread.** AppKit posts both on the main thread, with the application
//! as the object; the observers name no object (any sender matches) and
//! no queue, so the function runs there, inside the post. It is
//! `Send + Sync`, so a post from any other thread is safe too.
//!
//! **Panics.** A panic in the function is caught and logged: unwinding on
//! through AppKit's and Foundation's frames is not defined. That call is
//! lost; the watch goes on.
//!
//! **Cost.** Nothing per frame and nothing at idle: two observers a watch,
//! made at install and removed at drop; per notification, one call.
//!
//! Off macOS, [`BackgroundWatch::install`] and [`ActiveWatch::install`]
//! return `None`, and [`app_active`] reads `None`.

/// Why the app went to the background. More causes may come: a match
/// needs a wildcard arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Background {
    /// Another app became active (`NSApplicationDidResignActiveNotification`).
    Deactivated,
    /// The app was hidden (`NSApplicationDidHideNotification`).
    Hidden,
}

/// Observes the app going to the background until dropped
/// ([module docs](self)).
#[must_use = "the watch observes only while it is kept"]
pub struct BackgroundWatch {
    #[cfg(target_os = "macos")]
    observers: [macos::Observer; 2],
}

impl std::fmt::Debug for BackgroundWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundWatch").finish_non_exhaustive()
    }
}

impl BackgroundWatch {
    /// Calls `on` each time the app resigns active or hides, until the
    /// watch drops; a panic in `on` is caught and logged. `None` off macOS.
    #[cfg(target_os = "macos")]
    pub fn install(on: impl Fn(Background) + Send + Sync + 'static) -> Option<Self> {
        Some(Self {
            observers: macos::observe(Arc::new(on)),
        })
    }

    /// Off macOS there is no watch.
    #[cfg(not(target_os = "macos"))]
    pub fn install(on: impl Fn(Background) + Send + Sync + 'static) -> Option<Self> {
        let _ = on;
        None
    }
}

#[cfg(target_os = "macos")]
impl Drop for BackgroundWatch {
    fn drop(&mut self) {
        macos::remove(&self.observers);
    }
}

/// Observes the app's active state until dropped ([module docs](self)).
#[must_use = "the watch observes only while it is kept"]
pub struct ActiveWatch {
    #[cfg(target_os = "macos")]
    observers: [macos::Observer; 2],
}

impl std::fmt::Debug for ActiveWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveWatch").finish_non_exhaustive()
    }
}

impl ActiveWatch {
    /// Calls `on(false)` each time the app is about to resign active
    /// (`NSApplicationWillResignActiveNotification`) and `on(true)` each
    /// time it became active (`NSApplicationDidBecomeActiveNotification`),
    /// until the watch drops; a panic in `on` is caught and logged. `None`
    /// off macOS.
    #[cfg(target_os = "macos")]
    pub fn install(on: impl Fn(bool) + Send + Sync + 'static) -> Option<Self> {
        Some(Self {
            observers: macos::observe_active(Arc::new(on)),
        })
    }

    /// Off macOS there is no watch.
    #[cfg(not(target_os = "macos"))]
    pub fn install(on: impl Fn(bool) + Send + Sync + 'static) -> Option<Self> {
        let _ = on;
        None
    }
}

#[cfg(target_os = "macos")]
impl Drop for ActiveWatch {
    fn drop(&mut self) {
        macos::remove(&self.observers);
    }
}

/// Whether the app is active (`NSApplication.isActive`), read on the main
/// thread; `None` on another thread and off macOS, where a caller takes the
/// app as active.
#[must_use]
pub fn app_active() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use objc2_06::MainThreadMarker;
        use objc2_app_kit_03::NSApplication;
        MainThreadMarker::new().map(|mtm| NSApplication::sharedApplication(mtm).isActive())
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Posts `background`'s AppKit notification on the calling thread, with
/// no object: every [`BackgroundWatch`] in the process sees it. Off macOS
/// it does nothing.
#[cfg(feature = "testing")]
pub fn post(background: Background) {
    #[cfg(target_os = "macos")]
    macos::post(macos::name(background));
    #[cfg(not(target_os = "macos"))]
    let _ = background;
}

#[cfg(target_os = "macos")]
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod macos {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr::NonNull;
    use std::sync::Arc;

    use block2_06::RcBlock;
    use objc2_06::rc::Retained;
    use objc2_06::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_app_kit_03::{
        NSApplicationDidBecomeActiveNotification, NSApplicationDidHideNotification,
        NSApplicationDidResignActiveNotification, NSApplicationWillResignActiveNotification,
    };
    use objc2_foundation_03::{NSNotification, NSNotificationCenter, NSNotificationName};

    use super::Background;

    /// An observer token the default center returned.
    pub(super) type Observer = Retained<ProtocolObject<dyn NSObjectProtocol>>;

    /// `background`'s notification name.
    pub(super) fn name(background: Background) -> &'static NSNotificationName {
        // SAFETY: AppKit's notification names are immutable statics.
        unsafe {
            match background {
                Background::Deactivated => NSApplicationDidResignActiveNotification,
                Background::Hidden => NSApplicationDidHideNotification,
            }
        }
    }

    /// The name [`super::ActiveWatch`] observes for `active`: AppKit's
    /// did-become-active, or its will-resign-active.
    pub(super) fn active_name(active: bool) -> &'static NSNotificationName {
        // SAFETY: AppKit's notification names are immutable statics.
        unsafe {
            if active {
                NSApplicationDidBecomeActiveNotification
            } else {
                NSApplicationWillResignActiveNotification
            }
        }
    }

    /// One observer for each kind, calling `on` with it.
    pub(super) fn observe(on: Arc<dyn Fn(Background) + Send + Sync>) -> [Observer; 2] {
        [Background::Deactivated, Background::Hidden]
            .map(|background| observer(name(background), background, Arc::clone(&on)))
    }

    /// One observer for the app about to resign active and one for it
    /// having become active, calling `on` with the app's new state.
    pub(super) fn observe_active(on: Arc<dyn Fn(bool) + Send + Sync>) -> [Observer; 2] {
        [false, true].map(|active| observer(active_name(active), active, Arc::clone(&on)))
    }

    /// An observer of `name` calling `on(value)` inside a catch: a panic
    /// is logged, its payload dropped inside a catch of its own
    /// ([`drop_payload`](crate::app::host_seam::drop_payload)), so nothing
    /// unwinds into the center's frames.
    fn observer<T: Copy + std::fmt::Debug + Send + Sync + 'static>(
        name: &NSNotificationName,
        value: T,
        on: Arc<dyn Fn(T) + Send + Sync>,
    ) -> Observer {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| on(value))) {
                crate::app::host_seam::drop_payload(payload);
                tracing::error!(?value, "an app watch's function panicked");
            }
        });
        // SAFETY: no object (any sender matches: AppKit posts these with the
        // application), no queue (the block runs on the posting thread); the
        // block holds only an `Arc` of a `Send + Sync` function and a `Copy`
        // value that is `Send + Sync`, so it may run on any thread, and it
        // lets no panic out. The center copies the block.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                None,
                &block,
            )
        }
    }

    pub(super) fn remove(observers: &[Observer]) {
        let center = NSNotificationCenter::defaultCenter();
        for observer in observers {
            // SAFETY: each observer is a token this center returned.
            unsafe { center.removeObserver(observer.as_ref()) };
        }
    }

    #[cfg(feature = "testing")]
    pub(super) fn post(name: &NSNotificationName) {
        // SAFETY: a name AppKit posts; no object, no user info.
        unsafe {
            NSNotificationCenter::defaultCenter().postNotificationName_object(name, None);
        }
    }
}

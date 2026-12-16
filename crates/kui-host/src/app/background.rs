//! The app going to the background: it resigns active, or it hides.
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
//! **Thread.** AppKit posts both on the main thread, with the application
//! as the object; the observers name no object (any sender matches) and
//! no queue, so the function runs there, inside the post. It is
//! `Send + Sync`, so a post from any other thread is safe too.
//!
//! **Panics.** A panic in the function is caught and logged: unwinding on
//! through AppKit's and Foundation's frames is not defined. That call is
//! lost; the watch goes on.
//!
//! **Cost.** Nothing per frame and nothing at idle: two observers made at
//! install and removed at drop; per notification, one call.
//!
//! Off macOS, [`BackgroundWatch::install`] returns `None`.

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

/// Posts `background`'s AppKit notification on the calling thread, with
/// no object: every [`BackgroundWatch`] in the process sees it. Off macOS
/// it does nothing.
#[cfg(feature = "testing")]
pub fn post(background: Background) {
    #[cfg(target_os = "macos")]
    macos::post(background);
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
        NSApplicationDidHideNotification, NSApplicationDidResignActiveNotification,
    };
    use objc2_foundation_03::{NSNotification, NSNotificationCenter, NSNotificationName};

    use super::Background;

    /// An observer token the default center returned.
    pub(super) type Observer = Retained<ProtocolObject<dyn NSObjectProtocol>>;

    /// `background`'s notification name.
    fn name(background: Background) -> &'static NSNotificationName {
        // SAFETY: AppKit's notification names are immutable statics.
        unsafe {
            match background {
                Background::Deactivated => NSApplicationDidResignActiveNotification,
                Background::Hidden => NSApplicationDidHideNotification,
            }
        }
    }

    /// One observer for each kind, calling `on` inside a catch: a panic
    /// is logged, its payload dropped inside a catch of its own
    /// ([`drop_payload`](crate::app::host_seam::drop_payload)), so nothing
    /// unwinds into the center's frames.
    pub(super) fn observe(on: Arc<dyn Fn(Background) + Send + Sync>) -> [Observer; 2] {
        let center = NSNotificationCenter::defaultCenter();
        [Background::Deactivated, Background::Hidden].map(|background| {
            let on = Arc::clone(&on);
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                if let Err(payload) = catch_unwind(AssertUnwindSafe(|| on(background))) {
                    crate::app::host_seam::drop_payload(payload);
                    tracing::error!(?background, "the background watch's function panicked");
                }
            });
            // SAFETY: no object (any sender matches: AppKit posts both with
            // the application), no queue (the block runs on the posting
            // thread); the block holds only an `Arc` of a `Send + Sync`
            // function, so it may run on any thread, and it lets no panic
            // out. The center copies the block.
            unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(name(background)),
                    None,
                    None,
                    &block,
                )
            }
        })
    }

    pub(super) fn remove(observers: &[Observer]) {
        let center = NSNotificationCenter::defaultCenter();
        for observer in observers {
            // SAFETY: each observer is a token this center returned.
            unsafe { center.removeObserver(observer.as_ref()) };
        }
    }

    #[cfg(feature = "testing")]
    pub(super) fn post(background: Background) {
        // SAFETY: a name AppKit posts; no object, no user info.
        unsafe {
            NSNotificationCenter::defaultCenter()
                .postNotificationName_object(name(background), None);
        }
    }
}

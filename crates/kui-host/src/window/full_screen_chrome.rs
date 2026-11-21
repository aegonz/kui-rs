//! The menu bar and the Dock over a full-screen window (F-166).
//!
//! A visible window in front of a full-screen window makes the window
//! server composite it. With nothing in front, it can show the window's
//! layer straight on the display: the direct path. Plan 3 (2026-11-20) read
//! the windows in front of each full-screen run of first light's head, at
//! three drawables:
//! - **The panel, nothing in front:** every frame landed a refresh after
//!   its target outside one outside GPU event (c2g p50 9.2 ms, against
//!   17.5 ms in a window at two).
//! - **The DELL, the menu bar (the window server's, layer 24) and the
//!   window's own title strip in front:** composited. Three quarters of its
//!   frames landed a refresh later than in a window (c2g p50 2.18 refreshes
//!   against 1.18).
//!
//! The strip was in front at alpha 1 in two of plan 3's eight full-screen
//! runs, one of them with the menu bar. In full screen AppKit shows the
//! strip with the menu bar when the pointer reaches the top of the screen.
//!
//! [`FullScreenChrome`] hides both. Once the window's move into full screen
//! has ended (`NSWindowDidEnterFullScreenNotification`), it sets the app's
//! presentation options to hide the menu bar and the Dock in place of
//! AppKit's auto-hide forms. Once the move out has ended
//! (`NSWindowDidExitFullScreenNotification`), it takes out the bits it
//! added, if AppKit's move out left them. Dropped while they are still set,
//! it takes them out too; with the app's options still full screen (its
//! window closed full screen, say), it puts back the auto-hide forms it
//! replaced, which is AppKit's own full-screen set.
//!
//! **Not measured yet** (plan 4's full-screen arms read it; kui-app's
//! runner calls it only after that, F-179):
//! - With the menu bar hidden, AppKit is expected not to show the strip
//!   either. One plan-3 run is against it: HF2 on the panel, r1, had the
//!   strip in front and no menu bar listed.
//! - The options are set once, at the move in. Whether AppKit puts its
//!   auto-hide forms back later (a move to another space and back, another
//!   app in front and back) is not known.
//!
//! The options are the app's, not the window's, and AppKit applies them
//! only while the app is active: with another app in front, the menu bar
//! shows again when the pointer reaches the top. With two windows full
//! screen, the first one out shows the menu bar over the other.

#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// `NSApplicationPresentationOptions` bits, as AppKit defines them.
const AUTO_HIDE_DOCK: usize = 1 << 0;
const HIDE_DOCK: usize = 1 << 1;
const AUTO_HIDE_MENU_BAR: usize = 1 << 2;
const HIDE_MENU_BAR: usize = 1 << 3;
const DISABLE_PROCESS_SWITCHING: usize = 1 << 5;
const DISABLE_FORCE_QUIT: usize = 1 << 6;
const DISABLE_SESSION_TERMINATION: usize = 1 << 7;
const DISABLE_MENU_BAR_TRANSPARENCY: usize = 1 << 9;
const FULL_SCREEN: usize = 1 << 10;
const AUTO_HIDE_TOOLBAR: usize = 1 << 11;

/// The bits that need the Dock hidden or auto-hidden.
const NEEDS_DOCK: usize = DISABLE_PROCESS_SWITCHING
    | DISABLE_FORCE_QUIT
    | DISABLE_SESSION_TERMINATION
    | DISABLE_MENU_BAR_TRANSPARENCY;

/// The bits [`hide`] and [`show`] change options with. A set holding any
/// other bit (one the app set, or one a newer AppKit added) is left as it
/// is: `setPresentationOptions:` raises on a set it refuses, which would
/// abort the process, and [`valid`] knows only the rules for these.
const KNOWN: usize = AUTO_HIDE_DOCK
    | HIDE_DOCK
    | AUTO_HIDE_MENU_BAR
    | HIDE_MENU_BAR
    | FULL_SCREEN
    | AUTO_HIDE_TOOLBAR;

/// Whether `setPresentationOptions:` takes `options`. AppKit raises on any
/// other set; these are the rules its documentation states:
/// - the Dock is hidden or auto-hidden, not both, and so is the menu bar;
/// - a hidden menu bar needs a hidden Dock;
/// - an auto-hidden menu bar, and each bit of [`NEEDS_DOCK`], needs the Dock
///   hidden or auto-hidden;
/// - an auto-hidden toolbar needs full screen. This rule also asks for an
///   auto-hidden menu bar, which is stricter than AppKit's header: [`hide`]
///   never keeps the bit, and [`show`] then leaves a set AppKit would take.
const fn valid(options: usize) -> bool {
    const fn has(options: usize, bits: usize) -> bool {
        options & bits == bits
    }
    const BOTH_DOCKS: usize = AUTO_HIDE_DOCK | HIDE_DOCK;
    const BOTH_MENU_BARS: usize = AUTO_HIDE_MENU_BAR | HIDE_MENU_BAR;
    let dock = options & BOTH_DOCKS != 0;
    !has(options, BOTH_DOCKS)
        && !has(options, BOTH_MENU_BARS)
        && (!has(options, HIDE_MENU_BAR) || has(options, HIDE_DOCK))
        && (!has(options, AUTO_HIDE_MENU_BAR) || dock)
        && (options & NEEDS_DOCK == 0 || dock)
        && (!has(options, AUTO_HIDE_TOOLBAR) || has(options, FULL_SCREEN | AUTO_HIDE_MENU_BAR))
}

/// The auto-hide forms [`hide`] replaces.
const AUTO_HIDES: usize = AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR | AUTO_HIDE_TOOLBAR;

/// What to do with the app's options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Set `options`; `added` are the bits this window now owns in them, and
    /// `replaced` the auto-hide forms it took out for them.
    Set {
        options: usize,
        added: usize,
        replaced: usize,
    },
    /// Nothing to change.
    Keep,
    /// The change would leave a set AppKit refuses: nothing is changed.
    Refused,
}

/// The window's move in ended, the app's options at `options`: hide the
/// menu bar and the Dock in place of their auto-hide forms (and the
/// toolbar's, which needs an auto-hidden menu bar). `added` is the bits
/// that were not set before, `replaced` the auto-hide forms taken out.
const fn hide(options: usize) -> Step {
    let set = (options & !AUTO_HIDES) | HIDE_DOCK | HIDE_MENU_BAR;
    if set == options {
        Step::Keep
    } else if options & !KNOWN == 0 && valid(set) {
        Step::Set {
            options: set,
            added: set & !options & (HIDE_DOCK | HIDE_MENU_BAR),
            replaced: options & AUTO_HIDES,
        }
    } else {
        Step::Refused
    }
}

/// The window's move out ended, or its watcher is dropped, the app's
/// options at `options`: take out the `added` bits still in them. While
/// the options still say full screen (a drop before the move out), put the
/// `replaced` auto-hide forms back in their place, as AppKit's own
/// full-screen set has them: the menu bar and the Dock neither hidden nor
/// auto-hidden over a full-screen window is a set nothing else makes.
const fn show(options: usize, added: usize, replaced: usize) -> Step {
    let left = options & added;
    let back = if options & FULL_SCREEN != 0 {
        replaced & AUTO_HIDES
    } else {
        0
    };
    let set = (options & !left) | back;
    if left == 0 {
        Step::Keep
    } else if options & !KNOWN == 0 && valid(set) {
        Step::Set {
            options: set,
            added: 0,
            replaced: 0,
        }
    } else {
        Step::Refused
    }
}

/// What a [`FullScreenChrome`] did so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChromeCounts {
    /// Moves in that hid the menu bar and the Dock.
    pub hides: u32,
    /// Moves out that took this window's bits back out.
    pub shows: u32,
    /// Changes not made because AppKit would refuse the options, or they
    /// held a bit this module does not change options with.
    pub refused: u32,
    /// The app's options (`NSApplicationPresentationOptions`) after the
    /// newest move's change, or as read when it changed nothing.
    pub options: usize,
    /// The newest move's notification ([`kui_frame::timings::stamp_ns`];
    /// 0: none yet).
    pub changed_ns: u64,
}

/// The state the notifications' blocks share. Atomics: the blocks run on
/// the main queue and must be sendable, and the counts are read on the main
/// thread.
#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
struct Shared {
    added: AtomicUsize,
    replaced: AtomicUsize,
    hides: AtomicU32,
    shows: AtomicU32,
    refused: AtomicU32,
    options: AtomicUsize,
    changed_ns: AtomicU64,
}

#[cfg(target_os = "macos")]
impl Shared {
    /// The window's move in (`entered`) or out ended, or its watcher is
    /// dropped (`false`): change the app's options. On the main thread only;
    /// elsewhere nothing happens.
    fn moved(&self, entered: bool) {
        use objc2_06::MainThreadMarker;
        use objc2_app_kit_03::{NSApplication, NSApplicationPresentationOptions};

        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        self.changed_ns.store(
            kui_frame::timings::stamp_ns(std::time::Instant::now()),
            Ordering::Release,
        );
        let app = NSApplication::sharedApplication(mtm);
        let now = app.presentationOptions().0;
        let step = if entered {
            hide(now)
        } else {
            show(
                now,
                self.added.load(Ordering::Acquire),
                self.replaced.load(Ordering::Acquire),
            )
        };
        let options = match step {
            Step::Set {
                options,
                added,
                replaced,
            } => {
                app.setPresentationOptions(NSApplicationPresentationOptions(options));
                if entered {
                    self.added.fetch_or(added, Ordering::AcqRel);
                    self.replaced.fetch_or(replaced, Ordering::AcqRel);
                    self.hides.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.added.store(0, Ordering::Release);
                    self.replaced.store(0, Ordering::Release);
                    self.shows.fetch_add(1, Ordering::Relaxed);
                }
                options
            }
            Step::Keep => {
                if !entered {
                    self.added.store(0, Ordering::Release);
                    self.replaced.store(0, Ordering::Release);
                }
                now
            }
            Step::Refused => {
                self.refused.fetch_add(1, Ordering::Relaxed);
                now
            }
        };
        self.options.store(options, Ordering::Release);
    }
}

/// Hides the menu bar and the Dock while one window is full screen.
///
/// See the module doc. Made on the main thread for a window; dropping it,
/// on the main thread, stops watching and takes out the bits it still owns.
#[derive(Debug)]
pub struct FullScreenChrome {
    #[cfg(target_os = "macos")]
    shared: std::sync::Arc<Shared>,
    #[cfg(target_os = "macos")]
    observers: Vec<
        objc2_06::rc::Retained<
            objc2_06::runtime::ProtocolObject<dyn objc2_06::runtime::NSObjectProtocol>,
        >,
    >,
}

impl FullScreenChrome {
    /// Watch `window`'s moves into and out of full screen. A window already
    /// full screen hides them at once. `None` off the main thread, for a
    /// window that is not an AppKit window, and off macOS.
    #[cfg(target_os = "macos")]
    pub fn for_window(window: &winit::window::Window) -> Option<Self> {
        use std::ptr::NonNull;
        use std::sync::Arc;

        use block2_06::RcBlock;
        use objc2_06::MainThreadMarker;
        use objc2_06::runtime::AnyObject;
        use objc2_app_kit_03::{
            NSView, NSWindowDidEnterFullScreenNotification, NSWindowDidExitFullScreenNotification,
            NSWindowStyleMask,
        };
        use objc2_foundation_03::{NSNotification, NSNotificationCenter, NSOperationQueue};
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let _mtm = MainThreadMarker::new()?;
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // SAFETY: the borrowed handle keeps `ns_view` a live NSView for this
        // call, and this runs on the main thread (`_mtm` above), where
        // AppKit's views are used.
        let view: &NSView = unsafe { appkit.ns_view.cast().as_ref() };
        let ns_window = view.window()?;
        let shared = Arc::new(Shared::default());
        let center = NSNotificationCenter::defaultCenter();
        let queue = NSOperationQueue::mainQueue();
        let object: &AnyObject = &ns_window;
        // SAFETY: AppKit's notification names are immutable statics.
        let names = unsafe {
            [
                (NSWindowDidEnterFullScreenNotification, true),
                (NSWindowDidExitFullScreenNotification, false),
            ]
        };
        let observers = names
            .into_iter()
            .map(|(name, entered)| {
                let shared = Arc::clone(&shared);
                let block = RcBlock::new(move |_: NonNull<NSNotification>| shared.moved(entered));
                // SAFETY: `object` is the window, these notifications'
                // object; the main queue runs the block on the main thread,
                // and the block holds only an `Arc` of atomics, which may
                // move between threads. The center copies the block.
                unsafe {
                    center.addObserverForName_object_queue_usingBlock(
                        Some(name),
                        Some(object),
                        Some(&queue),
                        &block,
                    )
                }
            })
            .collect();
        if ns_window
            .styleMask()
            .contains(NSWindowStyleMask::FullScreen)
        {
            shared.moved(true);
        }
        Some(Self { shared, observers })
    }

    /// Off macOS there is no chrome to hide.
    #[cfg(not(target_os = "macos"))]
    pub fn for_window(window: &winit::window::Window) -> Option<Self> {
        let _ = window;
        None
    }

    /// What it did so far.
    pub fn counts(&self) -> ChromeCounts {
        #[cfg(target_os = "macos")]
        {
            let shared = &self.shared;
            ChromeCounts {
                hides: shared.hides.load(Ordering::Relaxed),
                shows: shared.shows.load(Ordering::Relaxed),
                refused: shared.refused.load(Ordering::Relaxed),
                options: shared.options.load(Ordering::Acquire),
                changed_ns: shared.changed_ns.load(Ordering::Acquire),
            }
        }
        #[cfg(not(target_os = "macos"))]
        ChromeCounts::default()
    }
}

#[cfg(target_os = "macos")]
impl Drop for FullScreenChrome {
    /// Stop watching, and take out the bits this window still owns (its
    /// window closed full screen, say), as a move out would; with the
    /// options still full screen, the auto-hide forms go back in.
    fn drop(&mut self) {
        let center = objc2_foundation_03::NSNotificationCenter::defaultCenter();
        for observer in &self.observers {
            // SAFETY: each observer is a token this center returned.
            unsafe { center.removeObserver(observer.as_ref()) };
        }
        if self.shared.added.load(Ordering::Acquire) != 0 {
            self.shared.moved(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AppKit's options for a window in full screen with the system's
    /// default settings.
    const APPKIT_FULL_SCREEN: usize = FULL_SCREEN | AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR;

    #[test]
    fn the_move_in_hides_the_menu_bar_and_the_dock() {
        assert_eq!(
            hide(APPKIT_FULL_SCREEN),
            Step::Set {
                options: FULL_SCREEN | HIDE_DOCK | HIDE_MENU_BAR,
                added: HIDE_DOCK | HIDE_MENU_BAR,
                replaced: AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR,
            }
        );
        assert_eq!(
            hide(APPKIT_FULL_SCREEN | AUTO_HIDE_TOOLBAR),
            Step::Set {
                options: FULL_SCREEN | HIDE_DOCK | HIDE_MENU_BAR,
                added: HIDE_DOCK | HIDE_MENU_BAR,
                replaced: AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR | AUTO_HIDE_TOOLBAR,
            },
            "the toolbar's auto-hide needs the menu bar's"
        );
        assert_eq!(hide(FULL_SCREEN | HIDE_DOCK | HIDE_MENU_BAR), Step::Keep);
    }

    /// A bit the app had set before is not this window's to take out.
    #[test]
    fn the_move_in_owns_only_the_bits_it_added() {
        let Step::Set {
            options,
            added,
            replaced,
        } = hide(FULL_SCREEN | HIDE_DOCK | AUTO_HIDE_MENU_BAR)
        else {
            panic!("a change");
        };
        assert_eq!(added, HIDE_MENU_BAR);
        assert_eq!(replaced, AUTO_HIDE_MENU_BAR);
        assert_eq!(
            show(options & !FULL_SCREEN, added, replaced),
            Step::Set {
                options: HIDE_DOCK,
                added: 0,
                replaced: 0,
            }
        );
        assert_eq!(
            show(options, added, replaced),
            Step::Set {
                options: FULL_SCREEN | HIDE_DOCK | AUTO_HIDE_MENU_BAR,
                added: 0,
                replaced: 0,
            },
            "a drop in full screen gives the app's own Dock bit and AppKit's menu bar back"
        );
    }

    /// Dropped while its window is still full screen (first light drops the
    /// window first), the watcher leaves AppKit's own full-screen set, the
    /// one winit also sets, never full screen with no form for either.
    #[test]
    fn a_drop_in_full_screen_puts_appkits_forms_back() {
        let ours = HIDE_DOCK | HIDE_MENU_BAR;
        let autos = AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR;
        assert_eq!(
            show(FULL_SCREEN | ours, ours, autos),
            Step::Set {
                options: APPKIT_FULL_SCREEN,
                added: 0,
                replaced: 0,
            }
        );
        assert_eq!(
            show(FULL_SCREEN | ours, ours, autos | AUTO_HIDE_TOOLBAR),
            Step::Set {
                options: APPKIT_FULL_SCREEN | AUTO_HIDE_TOOLBAR,
                added: 0,
                replaced: 0,
            }
        );
        // Every set a drop or a move out can leave from AppKit's own is one
        // AppKit takes.
        for options in [APPKIT_FULL_SCREEN, APPKIT_FULL_SCREEN | AUTO_HIDE_TOOLBAR] {
            let Step::Set {
                options: hidden,
                added,
                replaced,
            } = hide(options)
            else {
                panic!("a change");
            };
            for now in [hidden, hidden & !FULL_SCREEN] {
                match show(now, added, replaced) {
                    Step::Set { options: set, .. } => {
                        assert!(valid(set));
                        assert_ne!(set, FULL_SCREEN, "full screen with no form for either");
                    }
                    step => panic!("{now:#x}: {step:?}"),
                }
            }
        }
    }

    #[test]
    fn the_move_out_takes_out_what_appkit_left() {
        let ours = HIDE_DOCK | HIDE_MENU_BAR;
        assert_eq!(show(0, ours, 0), Step::Keep, "AppKit restored its own");
        assert_eq!(
            show(ours, ours, AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR),
            Step::Set {
                options: 0,
                added: 0,
                replaced: 0,
            },
            "out of full screen, nothing goes back"
        );
        assert_eq!(
            show(ours | FULL_SCREEN | AUTO_HIDE_TOOLBAR, ours, 0),
            Step::Refused,
            "the toolbar's bit would be left without an auto-hidden menu bar"
        );
        assert!(!valid(DISABLE_FORCE_QUIT), "a disable bit needs a Dock bit");
    }

    /// A set holding a bit the module does not know (one the app set, or a
    /// newer AppKit's) is never changed.
    #[test]
    fn a_set_with_another_bit_is_left_alone() {
        const DISABLE_HIDE_APPLICATION: usize = 1 << 8;
        const DISABLE_SCREEN_CORNERS: usize = 1 << 15;
        for other in [
            DISABLE_HIDE_APPLICATION,
            DISABLE_SCREEN_CORNERS,
            DISABLE_PROCESS_SWITCHING,
        ] {
            assert_eq!(hide(APPKIT_FULL_SCREEN | other), Step::Refused);
            assert_eq!(
                show(
                    HIDE_DOCK | HIDE_MENU_BAR | other,
                    HIDE_DOCK | HIDE_MENU_BAR,
                    0
                ),
                Step::Refused
            );
        }
    }

    #[test]
    fn appkit_refuses_these_sets() {
        assert!(valid(0));
        assert!(valid(APPKIT_FULL_SCREEN | AUTO_HIDE_TOOLBAR));
        assert!(valid(FULL_SCREEN | HIDE_DOCK | HIDE_MENU_BAR));
        assert!(valid(HIDE_DOCK | DISABLE_PROCESS_SWITCHING));
        assert!(!valid(AUTO_HIDE_DOCK | HIDE_DOCK));
        assert!(!valid(HIDE_DOCK | AUTO_HIDE_MENU_BAR | HIDE_MENU_BAR));
        assert!(!valid(AUTO_HIDE_DOCK | HIDE_MENU_BAR));
        assert!(!valid(AUTO_HIDE_MENU_BAR));
        assert!(!valid(DISABLE_MENU_BAR_TRANSPARENCY));
        assert!(!valid(
            FULL_SCREEN | HIDE_DOCK | HIDE_MENU_BAR | AUTO_HIDE_TOOLBAR
        ));
        assert!(!valid(
            AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR | AUTO_HIDE_TOOLBAR
        ));
    }
}

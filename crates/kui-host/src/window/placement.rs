//! Window placement on macOS (design 1.12 §3.7, S1b): the connected
//! screens' facts, the title bar's inset, a window's frame and zoom, and
//! the notifications that tell its restore frame.
//!
//! Frames here are in points, in global coordinates **y down** from the
//! top of the main display (`CGMainDisplayID`, the one whose bottom-left
//! corner is AppKit's origin), as kui-session keeps them; AppKit's own are
//! y up, and each read flips with the main display's height, as winit does
//! (`flip_window_screen_coordinates`).
//!
//! Everything that asks AppKit runs on the main thread: each call checks
//! that it does, and answers nothing elsewhere. The UI thread never calls
//! here (host-seam rule 1).

/// A rectangle in global points, y down from the top of the main display.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Frame {
    /// The rectangle at `(x, y)` sized `w` by `h`.
    #[must_use]
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    /// The content rectangle of a titled window whose outer frame is
    /// `self`, under a title bar `inset` points tall: the same left, width
    /// and bottom, its top `inset` lower (y down).
    #[must_use]
    pub fn content_for_outer(self, inset: f64) -> Self {
        Self::new(self.x, self.y + inset, self.w, (self.h - inset).max(0.0))
    }
}

/// One connected screen's facts, read at launch and when the display set
/// changes.
#[derive(Clone, Debug, PartialEq)]
pub struct HostScreen {
    /// Its `CGDirectDisplayID`: stable while it stays connected, reused
    /// across reconnections, so never saved (a run may compare it with an
    /// earlier reading of its own). 0 when AppKit gives none.
    pub id: u32,
    /// Its UUID (`CGDisplayCreateUUIDFromDisplayID`), upper-case and
    /// hyphenated; `None` when the system has none.
    pub uuid: Option<String>,
    /// Its EDID vendor, model and serial numbers (0 when unknown).
    pub vendor: u32,
    pub model: u32,
    pub serial: u32,
    /// The name a person sees (`localizedName`).
    pub name: String,
    /// Its backing scale factor.
    pub scale: f64,
    /// Its whole frame: two screens never share one, so it names the screen
    /// a window is on ([`HostWindow::screen`]) until the displays are
    /// rearranged.
    pub frame: Frame,
    /// Its visible frame: below the menu bar, beside the Dock. While a
    /// window is in full screen on it, that Space's, which has neither.
    pub visible: Frame,
    /// Whether it is the main display (`CGMainDisplayID`).
    pub main: bool,
}

/// A window as AppKit has it now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostWindow {
    /// Its outer frame.
    pub frame: Frame,
    /// `-isZoomed`.
    pub zoomed: bool,
    /// The whole frame of the screen it is on ([`HostScreen::frame`]);
    /// `None` while it is on none.
    pub screen: Option<Frame>,
    /// That screen's display number ([`HostScreen::id`]): when the displays
    /// are rearranged, another display can take the frame the window's
    /// was at, and only the number tells them apart. `None` while it is on
    /// no screen, or on one with no number (where [`HostScreen::id`] is 0).
    pub display: Option<u32>,
}

/// A placement notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacementEvent {
    /// `NSWindowWillStartLiveResizeNotification`.
    WillStartLiveResize,
    /// `NSWindowDidEndLiveResizeNotification`: after the final size change.
    DidEndLiveResize,
    /// `NSWindowWillEnterFullScreenNotification`.
    WillEnterFullScreen,
    /// `NSWindowDidEnterFullScreenNotification`.
    DidEnterFullScreen,
    /// `NSWindowDidExitFullScreenNotification`.
    DidExitFullScreen,
    /// `NSApplicationDidChangeScreenParametersNotification`: a display was
    /// connected, removed or rearranged, or its visible frame changed.
    ScreensChanged,
}

/// The frame a window goes back to from a zoom or full screen: its
/// restore frame (design 1.12 §3.7, rule R1, AppKit's own).
///
/// It is the last frame seen while the window was neither zoomed nor in
/// full screen. The frame is read once at the end of a main-loop turn in
/// which it may have changed, with `-isZoomed`: a zoomed window's frame is
/// not kept. AppKit runs a zoom's whole animation inside one turn, so a
/// turn's end never sees a frame on the way to a zoom (recorded on macOS 27
/// with the `placement_recorder` example). From `WillEnterFullScreen` until
/// `DidExitFullScreen`, or until a failed entry thaws it, nothing is seen.
/// It is seeded at open with the frame AppKit gave, before a restored zoom.
///
/// A zoom made while in full screen is not restored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RestoreTracker {
    restore: Frame,
    /// The newest frame seen in this turn.
    seen: Option<Frame>,
    /// From `WillEnterFullScreen` until the window left full screen.
    frozen: bool,
    /// From `DidEnterFullScreen` until `DidExitFullScreen`.
    entered: bool,
    /// From `WillStartLiveResize` until `DidEndLiveResize`.
    live: bool,
}

impl RestoreTracker {
    /// A window that opened at `frame`.
    #[must_use]
    pub const fn seeded(frame: Frame) -> Self {
        Self {
            restore: frame,
            seen: None,
            frozen: false,
            entered: false,
            live: false,
        }
    }

    /// A notification, in the order AppKit posted it.
    pub fn note(&mut self, event: PlacementEvent) {
        match event {
            PlacementEvent::WillEnterFullScreen => {
                self.frozen = true;
                self.seen = None;
            }
            PlacementEvent::DidEnterFullScreen => self.entered = true,
            PlacementEvent::DidExitFullScreen => self.thaw(),
            PlacementEvent::WillStartLiveResize => self.live = true,
            PlacementEvent::DidEndLiveResize => self.live = false,
            PlacementEvent::ScreensChanged => {}
        }
    }

    /// The window's frame, read at the turn's end.
    pub fn frame(&mut self, frame: Frame) {
        if !self.frozen {
            self.seen = Some(frame);
        }
    }

    /// The end of a main-loop turn, with the window's `-isZoomed`: the
    /// frame seen in it becomes the restore frame unless the window is
    /// zoomed or in full screen. Whether the restore frame changed.
    pub fn settle(&mut self, zoomed: bool) -> bool {
        match self.seen.take() {
            Some(frame) if !zoomed && !self.frozen && frame != self.restore => {
                self.restore = frame;
                true
            }
            _ => false,
        }
    }

    /// The window is out of full screen: it left, or its entry failed
    /// (winit reads no full screen, and no `DidEnterFullScreen` came).
    /// So is a live resize AppKit began for the entry.
    pub fn thaw(&mut self) {
        self.frozen = false;
        self.entered = false;
        self.live = false;
        self.seen = None;
    }

    /// The restore frame.
    #[must_use]
    pub const fn restore(&self) -> Frame {
        self.restore
    }

    /// Between `WillEnterFullScreen` and the window's leaving full screen.
    #[must_use]
    pub const fn frozen(&self) -> bool {
        self.frozen
    }

    /// In full screen: `DidEnterFullScreen` came, and no exit since.
    #[must_use]
    pub const fn full_screen(&self) -> bool {
        self.entered
    }

    /// In a live resize.
    #[must_use]
    pub const fn live(&self) -> bool {
        self.live
    }
}

#[cfg(target_os = "macos")]
pub(crate) use macos::ns_window;
#[cfg(target_os = "macos")]
pub use macos::{
    PlacementObserver, connected_screens, set_outer_frame, title_bar_inset, window_now,
};

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::ptr::NonNull;
    use std::rc::Rc;

    use block2_06::RcBlock;
    use objc2_06::MainThreadMarker;
    use objc2_06::rc::Retained;
    use objc2_06::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
    use objc2_app_kit_03::{NSScreen, NSView, NSWindow, NSWindowStyleMask};
    use objc2_core_foundation_03::{CFRetained, CFUUID};
    use objc2_core_graphics_03::{
        CGDisplayBounds, CGDisplayModelNumber, CGDisplaySerialNumber, CGDisplayVendorNumber,
        CGMainDisplayID,
    };
    use objc2_foundation_03::{
        NSNotification, NSNotificationCenter, NSNotificationName, NSNumber, NSPoint, NSRect,
        NSSize, ns_string,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{Frame, HostScreen, HostWindow, PlacementEvent};
    use crate::ns_string::utf8_of;

    // ColorSync exports the display's UUID (`CGDisplayCreateUUIDFromDisplayID`,
    // declared in CoreGraphics' headers but in ColorSync's export list
    // only). It returns a new reference (the Create rule), or null.
    #[link(name = "ColorSync", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *mut CFUUID;
    }

    /// The main display's height: AppKit's y-up frames flip against it.
    fn main_height() -> f64 {
        CGDisplayBounds(CGMainDisplayID()).size.height
    }

    /// AppKit's y-up `rect` as a y-down [`Frame`].
    fn flipped(rect: NSRect, main_height: f64) -> Frame {
        Frame::new(
            rect.origin.x,
            main_height - rect.origin.y - rect.size.height,
            rect.size.width,
            rect.size.height,
        )
    }

    /// A y-down [`Frame`] as AppKit's y-up rect: [`flipped`]'s inverse.
    fn unflipped(frame: Frame, main_height: f64) -> NSRect {
        NSRect::new(
            NSPoint::new(frame.x, main_height - frame.y - frame.h),
            NSSize::new(frame.w, frame.h),
        )
    }

    /// The display's UUID as text, if the system has one.
    fn uuid_of(display: u32) -> Option<String> {
        // SAFETY: a C call with a plain id; it returns null or a +1
        // reference, owned from here and released on drop.
        let raw = NonNull::new(unsafe { CGDisplayCreateUUIDFromDisplayID(display) })?;
        // SAFETY: `raw` is a non-null CFUUID this code owns (Create rule).
        let uuid: CFRetained<CFUUID> = unsafe { CFRetained::from_raw(raw) };
        // A UUID's text is ASCII: CFString's own `Display` reads it whole.
        CFUUID::new_string(None, Some(&uuid))
            .as_deref()
            .map(ToString::to_string)
    }

    /// The connected screens, in AppKit's order (`NSScreen.screens`: the
    /// first holds the menu bar). A mirrored display that has no screen of
    /// its own is not listed. None off the main thread.
    pub fn connected_screens() -> Vec<HostScreen> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Vec::new();
        };
        let main = CGMainDisplayID();
        let height = main_height();
        NSScreen::screens(mtm)
            .iter()
            .map(|screen| screen_facts(&screen, main, height))
            .collect()
    }

    /// The display `screen` shows on, by its `CGDirectDisplayID`, as winit
    /// reads it: `-[NSScreen CGDirectDisplayID]` came with macOS 26, above
    /// KUI's floor (`tests/macos_floor.rs` refuses it). It builds a
    /// dictionary, so it is asked once for each reading of the screens,
    /// and once for each reading of a window ([`window_now`]: at the end of
    /// each turn whose events moved or resized it, so once a turn through
    /// a drag).
    fn display_id(screen: &NSScreen) -> Option<u32> {
        let number = screen
            .deviceDescription()
            .objectForKey(ns_string!("NSScreenNumber"))?;
        Some(number.downcast_ref::<NSNumber>()?.unsignedIntValue())
    }

    fn screen_facts(screen: &NSScreen, main: u32, main_height: f64) -> HostScreen {
        // A screen with no number has no UUID and no EDID numbers, and is
        // matched by its name.
        let id = display_id(screen);
        HostScreen {
            id: id.unwrap_or(0),
            uuid: id.and_then(uuid_of),
            vendor: id.map_or(0, |id| CGDisplayVendorNumber(id)),
            model: id.map_or(0, |id| CGDisplayModelNumber(id)),
            serial: id.map_or(0, |id| CGDisplaySerialNumber(id)),
            name: utf8_of(&screen.localizedName(), str::to_owned).unwrap_or_default(),
            scale: screen.backingScaleFactor(),
            frame: flipped(screen.frame(), main_height),
            visible: flipped(screen.visibleFrame(), main_height),
            main: id == Some(main),
        }
    }

    /// The style mask winit gives a decorated window of these attributes
    /// (`window_delegate.rs`: titled, closable, miniaturizable, and
    /// resizable unless asked not to be).
    fn style_mask(resizable: bool) -> NSWindowStyleMask {
        let mask = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable;
        if resizable {
            mask | NSWindowStyleMask::Resizable
        } else {
            mask
        }
    }

    /// The height of a decorated window's title bar.
    ///
    /// Its outer frame's height less its content's
    /// (`+contentRectForFrameRect:styleMask:`, asked of a fixed rectangle,
    /// with no window). `None` off the main thread.
    pub fn title_bar_inset(resizable: bool) -> Option<f64> {
        let mtm = MainThreadMarker::new()?;
        let outer = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0));
        let content =
            NSWindow::contentRectForFrameRect_styleMask(outer, style_mask(resizable), mtm);
        Some((outer.size.height - content.size.height).max(0.0))
    }

    /// `window`'s AppKit window: `None` off the main thread, or for a
    /// window that is not an AppKit window.
    pub(crate) fn ns_window(window: &winit::window::Window) -> Option<Retained<NSWindow>> {
        let _mtm = MainThreadMarker::new()?;
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // SAFETY: the borrowed handle keeps `ns_view` a live NSView for this
        // call, and this runs on the main thread (`_mtm` above), where
        // AppKit's views are used.
        let view: &NSView = unsafe { appkit.ns_view.cast().as_ref() };
        view.window()
    }

    /// `window` now: its frame, its zoom and its screen with its display
    /// number, in one lookup.
    ///
    /// `-isZoomed` is asked straight: winit's reading swaps the style mask
    /// of a window that is not titled and resizable, posting resizes of its
    /// own. `None` off the main thread, or for a window that is not an
    /// AppKit window.
    pub fn window_now(window: &winit::window::Window) -> Option<HostWindow> {
        let window = ns_window(window)?;
        let height = main_height();
        let screen = window.screen();
        Some(HostWindow {
            frame: flipped(window.frame(), height),
            zoomed: window.isZoomed(),
            screen: screen
                .as_ref()
                .map(|screen| flipped(screen.frame(), height)),
            display: screen.as_deref().and_then(display_id),
        })
    }

    /// Set `window`'s outer frame, and read back the frame AppKit kept.
    ///
    /// `frame` is in global points, y down, as [`window_now`] reads it;
    /// one `-setFrame:display:NO` sets it, and what AppKit kept may
    /// differ. For a window not yet shown: AppKit can make a window
    /// elsewhere than asked (winit's position at creation is fitted onto
    /// a display), and a set before the first order-front holds where
    /// creation did not, on a display beside the main one too. One call,
    /// not winit's content size then outer position, so no frame between
    /// the two is ever applied. `None` off the main thread, or for a
    /// window that is not an AppKit window.
    pub fn set_outer_frame(window: &winit::window::Window, frame: Frame) -> Option<Frame> {
        let window = ns_window(window)?;
        let height = main_height();
        window.setFrame_display(unflipped(frame, height), false);
        Some(flipped(window.frame(), height))
    }

    /// The notifications the blocks push, in the order AppKit posted them;
    /// read and written on the main thread only.
    type Queue = Rc<RefCell<Vec<PlacementEvent>>>;

    /// Watches one window's placement notifications, and the display set's.
    ///
    /// Made on the main thread for a window, which it also makes not
    /// restorable (`setRestorable: NO`: KUI restores its own windows,
    /// AppKit's state restoration does not). Each notification's block
    /// runs at once, on the posting thread (no queue: AppKit posts these on
    /// the main thread), so it is in order with winit's own events. One
    /// posted on another thread is passed over. Dropping the observer, on
    /// the main thread, stops watching.
    pub struct PlacementObserver {
        queue: Queue,
        observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    }

    impl std::fmt::Debug for PlacementObserver {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("PlacementObserver")
                .field("observers", &self.observers.len())
                .finish_non_exhaustive()
        }
    }

    impl PlacementObserver {
        /// Watch `window`. `None` off the main thread, or for a window that
        /// is not an AppKit window.
        pub fn for_window(window: &winit::window::Window) -> Option<Self> {
            use objc2_app_kit_03::{
                NSApplicationDidChangeScreenParametersNotification,
                NSWindowDidEndLiveResizeNotification, NSWindowDidEnterFullScreenNotification,
                NSWindowDidExitFullScreenNotification, NSWindowWillEnterFullScreenNotification,
                NSWindowWillStartLiveResizeNotification,
            };

            let ns_window = ns_window(window)?;
            ns_window.setRestorable(false);
            let queue = Queue::default();
            let center = NSNotificationCenter::defaultCenter();
            // SAFETY: AppKit's notification names are immutable statics.
            let window_names: [(&NSNotificationName, PlacementEvent); 5] = unsafe {
                [
                    (
                        NSWindowWillStartLiveResizeNotification,
                        PlacementEvent::WillStartLiveResize,
                    ),
                    (
                        NSWindowDidEndLiveResizeNotification,
                        PlacementEvent::DidEndLiveResize,
                    ),
                    (
                        NSWindowWillEnterFullScreenNotification,
                        PlacementEvent::WillEnterFullScreen,
                    ),
                    (
                        NSWindowDidEnterFullScreenNotification,
                        PlacementEvent::DidEnterFullScreen,
                    ),
                    (
                        NSWindowDidExitFullScreenNotification,
                        PlacementEvent::DidExitFullScreen,
                    ),
                ]
            };
            // SAFETY: as above.
            let screens = unsafe { NSApplicationDidChangeScreenParametersNotification };
            let observed: &AnyObject = &ns_window;
            let watched = window_names
                .into_iter()
                .map(|(name, event)| (name, event, Some(observed)))
                .chain([(screens, PlacementEvent::ScreensChanged, None)]);
            let mut observers = Vec::with_capacity(window_names.len() + 1);
            for (name, event, object) in watched {
                let queue = Rc::clone(&queue);
                let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                    if MainThreadMarker::new().is_none() {
                        return;
                    }
                    // Borrowed only for a push or a take, neither of which
                    // calls AppKit, so it is always free.
                    match queue.try_borrow_mut() {
                        Ok(mut queue) => queue.push(event),
                        Err(_) => tracing::error!(?event, "a placement notification was dropped"),
                    }
                });
                // SAFETY: `object` is the window (or none, for the
                // application's notification); with no queue the block runs
                // on the posting thread, and it touches its `Rc` on the main
                // thread only, where the observer is also made and dropped.
                // The center copies the block.
                observers.push(unsafe {
                    center.addObserverForName_object_queue_usingBlock(
                        Some(name),
                        object,
                        None,
                        &block,
                    )
                });
            }
            Some(Self { queue, observers })
        }

        /// Moves the notifications since the last take into `into`, oldest
        /// first. With `into` kept by the caller, no allocation once both
        /// have grown to a burst's size.
        pub fn take(&self, into: &mut Vec<PlacementEvent>) {
            into.append(&mut self.queue.borrow_mut());
        }
    }

    impl Drop for PlacementObserver {
        fn drop(&mut self) {
            let center = NSNotificationCenter::defaultCenter();
            for observer in &self.observers {
                // SAFETY: each observer is a token this center returned.
                unsafe { center.removeObserver(observer.as_ref()) };
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{Frame, flipped, unflipped};

        /// A frame set goes to AppKit flipped against the main display, and
        /// reads back as it was: on the main display, on one above it
        /// (negative y down) and on one beside it.
        #[test]
        fn a_frame_set_reads_back_as_it_was() {
            for frame in [
                Frame::new(40.0, 60.0, 900.0, 600.0),
                Frame::new(-335.0, -1360.0, 900.0, 600.0),
                Frame::new(2675.0, -1005.0, 800.0, 500.0),
            ] {
                let rect = unflipped(frame, 982.0);
                assert_eq!(flipped(rect, 982.0), frame);
            }
            // y up: a window at the main display's top-left sits at its
            // height less its own.
            let rect = unflipped(Frame::new(0.0, 0.0, 900.0, 600.0), 982.0);
            assert_eq!((rect.origin.x, rect.origin.y), (0.0, 382.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Frame, PlacementEvent, RestoreTracker};

    const SEED: Frame = Frame::new(100.0, 80.0, 900.0, 628.0);
    const ZOOMED: Frame = Frame::new(0.0, 25.0, 1512.0, 920.0);

    /// Test 57, the seed: a window that opens zoomed (the zoom made after
    /// the seed, while hidden) keeps the frame AppKit gave as its restore
    /// frame, through the zoom's moves and resizes.
    #[test]
    fn the_creation_zoom_keeps_the_seed() {
        let mut tracker = RestoreTracker::seeded(SEED);
        tracker.frame(ZOOMED);
        tracker.frame(ZOOMED);
        assert!(!tracker.settle(true));
        assert_eq!(tracker.restore(), SEED);
        // A turn with no frame seen changes nothing, zoomed or not.
        assert!(!tracker.settle(false));
        assert_eq!(tracker.restore(), SEED);
    }

    /// Test 57: a zoomed window dragged until it reads as not zoomed takes
    /// the dragged frame as its restore frame.
    #[test]
    fn a_zoomed_window_dragged_is_normal_at_its_new_frame() {
        let mut tracker = RestoreTracker::seeded(SEED);
        tracker.frame(ZOOMED);
        assert!(!tracker.settle(true));
        let dragged = Frame::new(150.0, 145.0, 1512.0, 920.0);
        tracker.frame(dragged);
        assert!(tracker.settle(false));
        assert_eq!(tracker.restore(), dragged);
    }

    /// Test 57: full screen freezes the restore frame from its start, and
    /// a failed entry thaws it, so a later move is kept.
    #[test]
    fn a_failed_full_screen_entry_thaws() {
        let mut tracker = RestoreTracker::seeded(SEED);
        tracker.note(PlacementEvent::WillEnterFullScreen);
        tracker.frame(ZOOMED);
        assert!(!tracker.settle(false), "a frame seen while frozen");
        assert!(tracker.frozen() && !tracker.full_screen());
        tracker.thaw();
        let moved = Frame::new(140.0, 80.0, 900.0, 628.0);
        tracker.frame(moved);
        assert!(tracker.settle(false));
        assert_eq!(tracker.restore(), moved);
    }

    /// A full-screen round trip: the restore frame holds from the entry's
    /// start to the exit, and the frame the window comes back at is kept.
    #[test]
    fn full_screen_holds_the_restore_frame_until_it_exits() {
        let mut tracker = RestoreTracker::seeded(SEED);
        tracker.note(PlacementEvent::WillEnterFullScreen);
        tracker.frame(ZOOMED);
        tracker.note(PlacementEvent::DidEnterFullScreen);
        assert!(tracker.full_screen());
        assert!(!tracker.settle(false));
        tracker.note(PlacementEvent::DidExitFullScreen);
        assert!(!tracker.frozen() && !tracker.full_screen());
        tracker.frame(SEED);
        assert!(!tracker.settle(false), "the same frame");
        assert_eq!(tracker.restore(), SEED);
    }

    /// A live resize ends with its notification, and with a full-screen
    /// entry that failed (AppKit resizes the window live for one).
    #[test]
    fn a_live_resize_ends() {
        let mut tracker = RestoreTracker::seeded(SEED);
        tracker.note(PlacementEvent::WillStartLiveResize);
        assert!(tracker.live());
        tracker.note(PlacementEvent::DidEndLiveResize);
        assert!(!tracker.live());
        tracker.note(PlacementEvent::WillEnterFullScreen);
        tracker.note(PlacementEvent::WillStartLiveResize);
        tracker.thaw();
        assert!(!tracker.live(), "still live after the failed entry");
    }

    /// The content of a titled window is its outer frame less the title
    /// bar, at the top (y down): same left, width and bottom edge.
    #[test]
    fn the_content_sits_below_the_title_bar() {
        let outer = Frame::new(100.0, 50.0, 800.0, 628.0);
        assert_eq!(
            outer.content_for_outer(28.0),
            Frame::new(100.0, 78.0, 800.0, 600.0)
        );
        assert_eq!(outer.content_for_outer(0.0), outer);
        let short = Frame::new(0.0, 0.0, 10.0, 20.0).content_for_outer(28.0);
        assert!(short.h.abs() < f64::EPSILON, "{short:?}");
    }
}

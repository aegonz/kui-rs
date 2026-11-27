//! Fire-and-forget host calls: cursor, cursor visibility, pointer grab, IME.
//!
//! winit 0.30 runs a window's `set_cursor`, `set_cursor_visible`,
//! `set_cursor_grab`, `set_ime_allowed` and `set_ime_cursor_area`
//! synchronously on the main thread when another thread calls them
//! (`MainThreadBound::get_on_main`; on macOS even `maybe_queue_on_main`
//! waits), so a UI thread that called them waited for a main thread that
//! could be busy. A frame step instead writes the newest value of each
//! call into its window's [`HostCallCell`]. On the cell's clean-to-dirty
//! edge the write wakes the host once, through the [`HostCallSink`]; the
//! host takes the calls on its next turn and makes them on its own thread,
//! in [`HostCalls::in_order`]'s order ([`make_host_calls`]). The calls are
//! state: only the newest value of each matters, so the cell never fills,
//! and a call written while the main thread is busy is made late, with the
//! newest value.
//!
//! The host re-arms the latch first, then takes. A write that lands after
//! the take finds the cell clean and wakes the host again; one that lands
//! before it is in the take. The lock orders the calls themselves; the `queued` flag only
//! decides whether a wake is owed.

use std::sync::Arc;
#[cfg(any(test, feature = "testing"))]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::window::{CursorGrabMode, CursorIcon, Window};

use crate::window::WindowId;
use kui_types::{Color, Rect};

/// The host calls a window has written and the host has not taken yet.
/// Each field is the newest value of one call, `None` when it has not
/// changed since the last take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostCalls {
    /// `Window::set_cursor`.
    pub cursor: Option<CursorIcon>,
    /// `Window::set_cursor_visible`.
    pub cursor_visible: Option<bool>,
    /// `Window::set_cursor_grab`. Never set on macOS, where KUI does not
    /// grab the pointer.
    pub grab: Option<CursorGrabMode>,
    /// `Window::set_ime_allowed`: whether the focused element takes text.
    pub ime_allowed: Option<bool>,
    /// `Window::set_ime_cursor_area`: the focused text input's caret.
    pub ime_area: Option<ImeArea>,
    /// Native window background colour (`F-219`, `NSWindow` / content layer).
    pub background: Option<Color>,
}

impl HostCalls {
    /// Whether no call is carried.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Record a pending runtime window background colour change (`F-219`).
    pub const fn set_background(&mut self, color: Color) {
        self.background = Some(color);
    }

    /// Fold `newer` in: each call it carries replaces this one's. A newer
    /// IME switch drops the area held before it, which belongs to the field
    /// that had focus then; only an area written with or after the switch
    /// is kept.
    pub fn merge(&mut self, newer: Self) {
        self.cursor = newer.cursor.or(self.cursor);
        self.cursor_visible = newer.cursor_visible.or(self.cursor_visible);
        self.grab = newer.grab.or(self.grab);
        self.ime_allowed = newer.ime_allowed.or(self.ime_allowed);
        self.ime_area = if newer.ime_allowed.is_some() {
            newer.ime_area
        } else {
            newer.ime_area.or(self.ime_area)
        };
        self.background = newer.background.or(self.background);
    }

    /// The calls carried, in the order the host makes them: cursor,
    /// visibility, grab, IME allowed, IME area, background. IME is allowed
    /// before its area is set, so a field focused since the last take gets
    /// both, in that order. An area written before IME was switched off is not
    /// made: it belongs to a field that lost focus.
    pub fn in_order(self) -> impl Iterator<Item = HostCall> {
        let ime_area = self.ime_area.filter(|_| self.ime_allowed != Some(false));
        [
            self.cursor.map(HostCall::Cursor),
            self.cursor_visible.map(HostCall::CursorVisible),
            self.grab.map(HostCall::Grab),
            self.ime_allowed.map(HostCall::ImeAllowed),
            ime_area.map(HostCall::ImeArea),
            self.background.map(HostCall::Background),
        ]
        .into_iter()
        .flatten()
    }
}

/// Where the OS input method places its candidate window: the focused text
/// input's caret, in window logical coordinates, in whole pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImeArea {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width, at least 1.
    pub width: u32,
    /// Height, at least 1.
    pub height: u32,
}

impl ImeArea {
    /// The area for a caret `rect` in window logical coordinates: its
    /// origin and size each rounded to whole pixels, the size at least 1
    /// by 1. A caret that moves by less than half a pixel keeps its area,
    /// so it is not sent again.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "window logical coordinates are far inside i32, and the size is clamped to at \
                  least 1 before the cast"
    )]
    pub fn from_rect(rect: Rect) -> Self {
        Self {
            x: rect.left().round() as i32,
            y: rect.top().round() as i32,
            width: rect.width().round().max(1.0) as u32,
            height: rect.height().round().max(1.0) as u32,
        }
    }
}

/// One call the host makes on a window ([`HostCalls::in_order`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostCall {
    /// `Window::set_cursor`.
    Cursor(CursorIcon),
    /// `Window::set_cursor_visible`.
    CursorVisible(bool),
    /// `Window::set_cursor_grab`.
    Grab(CursorGrabMode),
    /// `Window::set_ime_allowed`.
    ImeAllowed(bool),
    /// `Window::set_ime_cursor_area`.
    ImeArea(ImeArea),
    /// Native window background colour (`F-219`).
    Background(Color),
}

/// Where a [`HostCallCell`] sends its wake: in production, the host's
/// event-loop proxy, which wakes the run loop without waiting.
pub trait HostCallSink: Send + Sync + 'static {
    /// Wake the host to take window `id`'s calls. Must not block; a host
    /// that has exited ignores it.
    fn queue(&self, id: WindowId);
}

/// A window's host calls, written by its UI thread and taken by the host.
/// See the module docs.
pub struct HostCallCell {
    id: WindowId,
    /// The calls not taken yet. Locked only to merge a write or to take.
    calls: Mutex<HostCalls>,
    /// Whether a wake is owed and not yet answered: set by the write that
    /// found the cell clean, cleared by the host before it takes.
    queued: AtomicBool,
    sink: Arc<dyn HostCallSink>,
}

impl HostCallCell {
    /// A clean cell for window `id`, waking its host through `sink`.
    pub fn new(id: WindowId, sink: Arc<dyn HostCallSink>) -> Self {
        Self {
            id,
            calls: Mutex::new(HostCalls::default()),
            queued: AtomicBool::new(false),
            sink,
        }
    }

    /// UI thread: fold `calls` into the cell and, when the cell was clean,
    /// wake the host once. An empty `calls` owes no wake. Never waits for
    /// the host: the lock is held only for the merge, and the wake is sent
    /// after it is released.
    pub fn write(&self, calls: HostCalls) {
        if calls.is_empty() {
            return;
        }
        self.calls.lock().merge(calls);
        // SeqCst: the host clears the flag before it locks, so a take that
        // missed this merge is ordered before this swap by the lock, and the
        // swap sees the flag cleared.
        if !self.queued.swap(true, Ordering::SeqCst) {
            self.sink.queue(self.id);
        }
    }

    /// Host: re-arm, then take every call written so far.
    pub fn take(&self) -> HostCalls {
        self.queued.store(false, Ordering::SeqCst);
        std::mem::take(&mut *self.calls.lock())
    }

    /// Host: [`Self::take`] when a wake is owed, else nothing, without
    /// locking. The host calls it at the start of every run-loop turn and
    /// before each window event, so the calls are made before any event of
    /// a later turn than their write is handled, and their wake, when it
    /// comes, finds the cell empty.
    pub fn take_if_queued(&self) -> Option<HostCalls> {
        // SeqCst, as `write`'s swap: a write whose swap this load misses
        // has also sent its wake, which takes it.
        self.queued.load(Ordering::SeqCst).then(|| self.take())
    }

    /// A cell whose wakes a [`CountingSink`] counts (`test`, `testing`):
    /// the loop harness and the headless step have no host.
    #[cfg(any(test, feature = "testing"))]
    pub fn counting(id: WindowId) -> (Arc<Self>, Arc<CountingSink>) {
        let sink = Arc::new(CountingSink::default());
        let cell = Self::new(id, Arc::clone(&sink) as Arc<dyn HostCallSink>);
        (Arc::new(cell), sink)
    }
}

/// Counts the wakes it receives and wakes nothing (`test`, `testing`).
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Default)]
pub struct CountingSink {
    wakes: AtomicU32,
}

#[cfg(any(test, feature = "testing"))]
impl CountingSink {
    /// The wakes received so far.
    pub fn wakes(&self) -> u32 {
        // Relaxed: a reader that must see a wake is ordered after the
        // writer by other means (a join, or the loop harness's probe lock).
        self.wakes.load(Ordering::Relaxed)
    }
}

#[cfg(any(test, feature = "testing"))]
impl HostCallSink for CountingSink {
    fn queue(&self, _id: WindowId) {
        self.wakes.fetch_add(1, Ordering::Relaxed);
    }
}

/// The window a host makes its calls on: the winit window, or a test's
/// recorder. Main thread only.
pub trait HostCallTarget {
    /// `Window::set_cursor`.
    fn set_cursor(&self, icon: CursorIcon);
    /// `Window::set_cursor_visible`.
    fn set_cursor_visible(&self, visible: bool);
    /// `Window::set_cursor_grab`.
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError>;
    /// `Window::set_ime_allowed`.
    fn set_ime_allowed(&self, allowed: bool);
    /// `Window::set_ime_cursor_area`, in window logical coordinates.
    fn set_ime_cursor_area(&self, area: ImeArea);
    /// Native window background colour (`F-219`, `NSWindow` and view layer).
    fn set_background(&self, color: Color) {
        let _ = color;
    }
}

impl HostCallTarget for Window {
    fn set_cursor(&self, icon: CursorIcon) {
        Self::set_cursor(self, icon);
    }

    fn set_cursor_visible(&self, visible: bool) {
        Self::set_cursor_visible(self, visible);
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError> {
        Self::set_cursor_grab(self, mode)
    }

    fn set_ime_allowed(&self, allowed: bool) {
        Self::set_ime_allowed(self, allowed);
    }

    // On macOS this reaches winit's `inputContext().expect("input context")`
    // (`platform_impl/macos/view.rs`) on the main thread: a view with no
    // input context panics there, as it did when the UI thread's call ran
    // on the main thread through winit's synchronous dispatch.
    fn set_ime_cursor_area(&self, area: ImeArea) {
        Self::set_ime_cursor_area(
            self,
            LogicalPosition::new(area.x, area.y),
            LogicalSize::new(area.width, area.height),
        );
    }

    fn set_background(&self, color: Color) {
        #[cfg(target_os = "macos")]
        {
            let _ = crate::graphics::metal_layer::set_window_background(self, color);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = color;
    }
}

/// Host: make window `id`'s taken `calls` on `target`, in
/// [`HostCalls::in_order`]'s order. A grab that fails is logged; the drag
/// then continues inside the window only.
pub fn make_host_calls(calls: HostCalls, target: &impl HostCallTarget, id: WindowId) {
    for call in calls.in_order() {
        match call {
            HostCall::Cursor(icon) => target.set_cursor(icon),
            HostCall::CursorVisible(visible) => target.set_cursor_visible(visible),
            HostCall::Grab(mode) => {
                if let Err(err) = target.set_cursor_grab(mode) {
                    tracing::warn!(
                        ?err,
                        ?mode,
                        window_id = ?id,
                        "set_cursor_grab failed; drag continues inside window only"
                    );
                }
            }
            HostCall::ImeAllowed(allowed) => target.set_ime_allowed(allowed),
            HostCall::ImeArea(area) => target.set_ime_cursor_area(area),
            HostCall::Background(color) => target.set_background(color),
        }
    }
}

/// Host: make the calls each of `windows` owes, on its own target, before
/// their wakes are delivered. A window that owes nothing costs one atomic
/// load and gets no call.
pub fn make_owed_host_calls<'a, T: HostCallTarget + 'a>(
    windows: impl IntoIterator<Item = (&'a HostCallCell, &'a T)>,
) {
    for (cell, target) in windows {
        if let Some(calls) = cell.take_if_queued() {
            make_host_calls(calls, target, cell.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::sync::{OnceLock, Weak};
    use std::time::Duration;

    use super::*;

    /// A host that takes the calls inside its wake, on the writer's thread.
    /// A cell that woke its host while holding its lock would deadlock here.
    #[derive(Default)]
    struct TakingSink {
        cell: OnceLock<Weak<HostCallCell>>,
        taken: Mutex<Vec<HostCalls>>,
    }

    impl HostCallSink for TakingSink {
        fn queue(&self, _id: WindowId) {
            let cell = self
                .cell
                .get()
                .and_then(Weak::upgrade)
                .expect("the cell outlives its writes");
            self.taken.lock().push(cell.take());
        }
    }

    /// Wakes a host on another thread through a channel.
    struct ChannelSink(mpsc::Sender<()>);

    impl HostCallSink for ChannelSink {
        fn queue(&self, _id: WindowId) {
            let _ = self.0.send(());
        }
    }

    /// Records the calls made on it, in order; its grab fails.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<HostCall>>);

    impl HostCallTarget for Recorder {
        fn set_cursor(&self, icon: CursorIcon) {
            self.0.lock().push(HostCall::Cursor(icon));
        }

        fn set_cursor_visible(&self, visible: bool) {
            self.0.lock().push(HostCall::CursorVisible(visible));
        }

        fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError> {
            self.0.lock().push(HostCall::Grab(mode));
            Err(winit::error::ExternalError::Ignored)
        }

        fn set_ime_allowed(&self, allowed: bool) {
            self.0.lock().push(HostCall::ImeAllowed(allowed));
        }

        fn set_ime_cursor_area(&self, area: ImeArea) {
            self.0.lock().push(HostCall::ImeArea(area));
        }

        fn set_background(&self, color: Color) {
            self.0.lock().push(HostCall::Background(color));
        }
    }

    fn cursor(icon: CursorIcon) -> HostCalls {
        HostCalls {
            cursor: Some(icon),
            ..HostCalls::default()
        }
    }

    const AREA: ImeArea = ImeArea {
        x: 10,
        y: 20,
        width: 1,
        height: 17,
    };

    #[test]
    fn a_write_wakes_the_host_once_until_it_takes() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        cell.write(cursor(CursorIcon::Pointer));
        assert_eq!(sink.wakes(), 1, "the clean-to-dirty edge wakes the host");
        cell.write(HostCalls {
            cursor_visible: Some(false),
            ..HostCalls::default()
        });
        assert_eq!(sink.wakes(), 1, "a dirty cell owes no second wake");
        assert_eq!(
            cell.take(),
            HostCalls {
                cursor: Some(CursorIcon::Pointer),
                cursor_visible: Some(false),
                ..HostCalls::default()
            },
            "one take gets every call written since the last"
        );
        assert!(cell.take().is_empty(), "a take empties the cell");
        cell.write(cursor(CursorIcon::Text));
        assert_eq!(sink.wakes(), 2, "a write after a take wakes the host again");
    }

    /// Several cursor changes while the main thread is busy reach it as one
    /// call, the newest.
    #[test]
    fn the_last_cursor_wins_within_one_drain() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        cell.write(HostCalls {
            cursor: Some(CursorIcon::Pointer),
            ime_allowed: Some(true),
            ..HostCalls::default()
        });
        cell.write(cursor(CursorIcon::Text));
        cell.write(cursor(CursorIcon::Grab));
        assert_eq!(sink.wakes(), 1, "one wake for the three writes");
        let recorder = Recorder::default();
        make_host_calls(cell.take(), &recorder, WindowId::next());
        assert_eq!(
            *recorder.0.lock(),
            [
                HostCall::Cursor(CursorIcon::Grab),
                HostCall::ImeAllowed(true)
            ],
            "the newest cursor is made once, and a call no newer write \
             carries stays"
        );
    }

    #[test]
    fn an_empty_write_owes_no_wake() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        cell.write(HostCalls::default());
        assert_eq!(sink.wakes(), 0);
        assert!(cell.take().is_empty());
    }

    #[test]
    fn the_host_makes_its_calls_in_a_fixed_order() {
        let bg = Color::rgb(240, 236, 228);
        let calls = HostCalls {
            cursor: Some(CursorIcon::Text),
            cursor_visible: Some(true),
            grab: Some(CursorGrabMode::Confined),
            ime_allowed: Some(true),
            ime_area: Some(AREA),
            background: Some(bg),
        };
        let recorder = Recorder::default();
        make_host_calls(calls, &recorder, WindowId::next());
        assert_eq!(
            *recorder.0.lock(),
            [
                HostCall::Cursor(CursorIcon::Text),
                HostCall::CursorVisible(true),
                HostCall::Grab(CursorGrabMode::Confined),
                HostCall::ImeAllowed(true),
                HostCall::ImeArea(AREA),
                HostCall::Background(bg),
            ],
            "IME is allowed before its area is set, background follows, and a failed grab stops \
             nothing after it"
        );
        let only_area = HostCalls {
            ime_area: Some(AREA),
            ..HostCalls::default()
        };
        assert_eq!(
            only_area.in_order().collect::<Vec<_>>(),
            [HostCall::ImeArea(AREA)],
            "only the calls carried are made"
        );
    }

    #[test]
    fn background_coalesces_last_write_and_runs_in_fixed_order() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        let first = Color::rgb(12, 16, 20);
        let second = Color::rgb(245, 242, 236);
        let mut a = HostCalls::default();
        a.set_background(first);
        let mut b = HostCalls::default();
        b.set_background(second);
        cell.write(a);
        cell.write(cursor(CursorIcon::Pointer));
        cell.write(b);
        assert_eq!(sink.wakes(), 1, "one wake for coalesced background writes");

        let recorder = Recorder::default();
        make_host_calls(cell.take(), &recorder, WindowId::next());
        assert_eq!(
            *recorder.0.lock(),
            [
                HostCall::Cursor(CursorIcon::Pointer),
                HostCall::Background(second),
            ],
            "newest background wins and runs after cursor in fixed order"
        );
        assert!(cell.take().is_empty());
    }

    #[test]
    fn an_area_written_before_ime_was_switched_off_is_not_made() {
        let (cell, _sink) = HostCallCell::counting(WindowId::next());
        cell.write(HostCalls {
            ime_area: Some(AREA),
            ..HostCalls::default()
        });
        cell.write(HostCalls {
            ime_allowed: Some(false),
            ..HostCalls::default()
        });
        assert_eq!(
            cell.take().in_order().collect::<Vec<_>>(),
            [HostCall::ImeAllowed(false)]
        );
    }

    /// IME switched off and on again within one drain (focus moved from one
    /// field to another through a non-text element): the host gets IME on
    /// and no area until the new field's caret is written, never the old
    /// field's.
    #[test]
    fn an_area_written_before_ime_went_off_and_on_again_is_not_made() {
        let (cell, _sink) = HostCallCell::counting(WindowId::next());
        cell.write(HostCalls {
            ime_area: Some(AREA),
            ..HostCalls::default()
        });
        cell.write(HostCalls {
            ime_allowed: Some(false),
            ..HostCalls::default()
        });
        cell.write(HostCalls {
            ime_allowed: Some(true),
            ..HostCalls::default()
        });
        assert_eq!(
            cell.take().in_order().collect::<Vec<_>>(),
            [HostCall::ImeAllowed(true)],
            "the old field's area is gone"
        );
        let new_area = ImeArea { x: 300, ..AREA };
        cell.write(HostCalls {
            ime_area: Some(AREA),
            ..HostCalls::default()
        });
        cell.write(HostCalls {
            ime_allowed: Some(true),
            ime_area: Some(new_area),
            ..HostCalls::default()
        });
        assert_eq!(
            cell.take().in_order().collect::<Vec<_>>(),
            [HostCall::ImeAllowed(true), HostCall::ImeArea(new_area)],
            "an area written with the switch is kept"
        );
    }

    #[test]
    fn a_host_that_takes_inside_its_wake_gets_every_write() {
        let sink = Arc::new(TakingSink::default());
        let cell = Arc::new(HostCallCell::new(
            WindowId::next(),
            Arc::clone(&sink) as Arc<dyn HostCallSink>,
        ));
        sink.cell
            .set(Arc::downgrade(&cell))
            .expect("the cell is set once");
        cell.write(cursor(CursorIcon::Pointer));
        cell.write(cursor(CursorIcon::Text));
        assert_eq!(
            *sink.taken.lock(),
            [cursor(CursorIcon::Pointer), cursor(CursorIcon::Text)],
            "the cell wakes outside its lock, and the take re-arms it before \
             taking, so each write after a take wakes the host again"
        );
    }

    /// A host that takes before it handles a window event: it makes the
    /// calls written so far, and the wake that follows finds nothing.
    #[test]
    fn a_take_before_an_event_leaves_the_wake_nothing() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        assert_eq!(cell.take_if_queued(), None, "a clean cell owes nothing");
        cell.write(HostCalls {
            ime_allowed: Some(true),
            ..HostCalls::default()
        });
        assert_eq!(
            cell.take_if_queued().and_then(|calls| calls.ime_allowed),
            Some(true)
        );
        assert!(cell.take().is_empty(), "the wake finds the cell empty");
        cell.write(cursor(CursorIcon::Text));
        assert_eq!(sink.wakes(), 2, "a write after the early take wakes again");
    }

    /// The drain at a run-loop turn's start: each window that owes calls has
    /// them made on its own window, and a clean window gets no call.
    #[test]
    fn a_turn_start_drain_makes_each_owed_window_s_calls_and_no_other() {
        let (owing, owing_sink) = HostCallCell::counting(WindowId::next());
        let (clean, _clean_sink) = HostCallCell::counting(WindowId::next());
        let (answered, _answered_sink) = HostCallCell::counting(WindowId::next());
        owing.write(HostCalls {
            ime_allowed: Some(true),
            ..HostCalls::default()
        });
        answered.write(cursor(CursorIcon::Text));
        let _ = answered.take();
        let targets = [
            Recorder::default(),
            Recorder::default(),
            Recorder::default(),
        ];
        make_owed_host_calls([
            (&*owing, &targets[0]),
            (&*clean, &targets[1]),
            (&*answered, &targets[2]),
        ]);
        assert_eq!(*targets[0].0.lock(), [HostCall::ImeAllowed(true)]);
        assert!(
            targets[1].0.lock().is_empty(),
            "a clean window gets nothing"
        );
        assert!(
            targets[2].0.lock().is_empty(),
            "a window whose wake was answered gets nothing"
        );
        assert!(owing.take().is_empty(), "the wake finds the cell empty");
        assert_eq!(owing_sink.wakes(), 1);
    }

    /// The latch under two threads: however the writes and the takes
    /// interleave, the host is woken for the last write, or takes it in a
    /// take it was already making.
    #[test]
    fn the_last_write_always_reaches_the_host() {
        const WRITES: i32 = 20_000;
        let (wakes, woken) = mpsc::channel();
        let cell = Arc::new(HostCallCell::new(
            WindowId::next(),
            Arc::new(ChannelSink(wakes)),
        ));
        let host = {
            let cell = Arc::clone(&cell);
            std::thread::spawn(move || {
                let mut last = None;
                while last != Some(WRITES - 1) {
                    woken
                        .recv_timeout(Duration::from_secs(5))
                        .expect("a write was left in the cell without a wake");
                    if let Some(area) = cell.take().ime_area {
                        last = Some(area.x);
                    }
                }
            })
        };
        for x in 0..WRITES {
            cell.write(HostCalls {
                ime_area: Some(ImeArea {
                    x,
                    y: 0,
                    width: 1,
                    height: 1,
                }),
                ..HostCalls::default()
            });
        }
        host.join().expect("the host took the last write");
    }

    #[test]
    fn an_ime_area_is_the_caret_in_whole_logical_pixels() {
        assert_eq!(
            ImeArea::from_rect(Rect::from_xywh(10.3, 20.6, 1.0, 17.2)),
            ImeArea {
                x: 10,
                y: 21,
                width: 1,
                height: 17,
            }
        );
        assert_eq!(
            ImeArea::from_rect(Rect::from_xywh(10.4, 20.6, 1.0, 17.2)),
            ImeArea::from_rect(Rect::from_xywh(10.3, 20.6, 1.0, 17.2)),
            "a sub-pixel move keeps the area"
        );
        assert_eq!(
            ImeArea::from_rect(Rect::from_xywh(-3.6, 0.0, 0.2, 0.0)),
            ImeArea {
                x: -4,
                y: 0,
                width: 1,
                height: 1,
            },
            "a caret scrolled past the left edge, or a degenerate one, still \
             gives an area of at least one pixel"
        );
    }
}

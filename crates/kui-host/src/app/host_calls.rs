//! Fire-and-forget host calls: cursor, cursor visibility, pointer grab, and
//! the text view's IME mode.
//!
//! winit 0.30 runs a window's `set_cursor`, `set_cursor_visible` and
//! `set_cursor_grab` synchronously on the main thread when another thread calls them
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
use winit::window::{CursorGrabMode, CursorIcon, Window};

use crate::window::WindowId;
use crate::window::text_view::TextView;
use kui_types::Color;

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
    /// The text view's mode: whether the focused node takes text. Sent
    /// when that changes.
    pub ime: Option<ImeMode>,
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

    /// Fold `newer` in: each call it carries replaces this one's.
    pub fn merge(&mut self, newer: Self) {
        self.cursor = newer.cursor.or(self.cursor);
        self.cursor_visible = newer.cursor_visible.or(self.cursor_visible);
        self.grab = newer.grab.or(self.grab);
        self.ime = newer.ime.or(self.ime);
        self.background = newer.background.or(self.background);
    }

    /// The calls carried, in the order the host makes them: the cursor's
    /// three, the IME mode, then the background.
    pub fn in_order(self) -> impl Iterator<Item = HostCall> {
        [
            self.cursor.map(HostCall::Cursor),
            self.cursor_visible.map(HostCall::CursorVisible),
            self.grab.map(HostCall::Grab),
            self.ime.map(HostCall::Ime),
            self.background.map(HostCall::Background),
        ]
        .into_iter()
        .flatten()
    }
}

/// How the host routes the window's keys (macOS: the text view's mode).
/// The window sends it when the focus starts or stops taking text
/// (`kui_core::node::NodeFlags::TEXT_INPUT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImeMode {
    /// The focus takes no text: each key goes to the window whole, with
    /// its text, and the text system is off, so the Character Viewer and
    /// dictation do not target the window.
    #[default]
    Disabled,
    /// The focus edits text: each key goes through the text system first,
    /// which turns it into text, a composition, or an editing command.
    Text,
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
    /// The text view's mode.
    Ime(ImeMode),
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

/// The window a host makes its calls on: the winit window and its text
/// view ([`WindowCalls`]), or a test's recorder. Main thread only.
pub trait HostCallTarget {
    /// `Window::set_cursor`.
    fn set_cursor(&self, icon: CursorIcon);
    /// `Window::set_cursor_visible`.
    fn set_cursor_visible(&self, visible: bool);
    /// `Window::set_cursor_grab`.
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError>;
    /// Route the window's keys by `mode`.
    fn set_ime_mode(&self, mode: ImeMode);
    /// Native window background colour (`F-219`, `NSWindow` and view layer).
    fn set_background(&self, color: Color) {
        let _ = color;
    }
}

/// A window as the host calls' target.
///
/// The cursor calls go to the winit window, and the IME mode to its text
/// view. A window with no text view
/// (one that is not AppKit's) ignores the mode, and keeps winit's default
/// key path with its IME off.
#[derive(Clone, Copy)]
pub struct WindowCalls<'a> {
    /// The window.
    pub window: &'a Window,
    /// Its text view, installed over winit's view (macOS).
    pub text: Option<&'a TextView>,
}

impl HostCallTarget for WindowCalls<'_> {
    fn set_cursor(&self, icon: CursorIcon) {
        self.window.set_cursor(icon);
    }

    fn set_cursor_visible(&self, visible: bool) {
        self.window.set_cursor_visible(visible);
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError> {
        self.window.set_cursor_grab(mode)
    }

    fn set_ime_mode(&self, mode: ImeMode) {
        if let Some(text) = self.text {
            text.set_mode(mode);
        }
    }

    fn set_background(&self, color: Color) {
        #[cfg(target_os = "macos")]
        {
            let _ = crate::graphics::metal_layer::set_window_background(self.window, color);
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
            HostCall::Ime(mode) => target.set_ime_mode(mode),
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

        fn set_ime_mode(&self, mode: ImeMode) {
            self.0.lock().push(HostCall::Ime(mode));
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
            ime: Some(ImeMode::Text),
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
                HostCall::Ime(ImeMode::Text)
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
            ime: Some(ImeMode::Text),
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
                HostCall::Ime(ImeMode::Text),
                HostCall::Background(bg),
            ],
            "background follows the IME mode, and a failed grab stops \
             nothing after it"
        );
        let only_mode = HostCalls {
            ime: Some(ImeMode::Disabled),
            ..HostCalls::default()
        };
        assert_eq!(
            only_mode.in_order().collect::<Vec<_>>(),
            [HostCall::Ime(ImeMode::Disabled)],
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

    /// The mode switched off and on again within one drain (focus moved
    /// from one field to another through a button): the newest mode is
    /// made, once.
    #[test]
    fn the_newest_mode_wins_within_one_drain() {
        let (cell, _sink) = HostCallCell::counting(WindowId::next());
        for mode in [ImeMode::Text, ImeMode::Disabled] {
            cell.write(HostCalls {
                ime: Some(mode),
                ..HostCalls::default()
            });
        }
        cell.write(cursor(CursorIcon::Pointer));
        assert_eq!(
            cell.take().in_order().collect::<Vec<_>>(),
            [
                HostCall::Cursor(CursorIcon::Pointer),
                HostCall::Ime(ImeMode::Disabled)
            ],
            "a newer write that carries no mode keeps it"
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
            ime: Some(ImeMode::Text),
            ..HostCalls::default()
        });
        assert_eq!(
            cell.take_if_queued().and_then(|calls| calls.ime),
            Some(ImeMode::Text)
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
            ime: Some(ImeMode::Text),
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
        assert_eq!(*targets[0].0.lock(), [HostCall::Ime(ImeMode::Text)]);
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
                // Only the last write carries `Grab`.
                let mut last = None;
                while last != Some(CursorIcon::Grab) {
                    woken
                        .recv_timeout(Duration::from_secs(5))
                        .expect("a write was left in the cell without a wake");
                    if let Some(icon) = cell.take().cursor {
                        last = Some(icon);
                    }
                }
            })
        };
        for x in 0..WRITES {
            let icon = if x == WRITES - 1 {
                CursorIcon::Grab
            } else if x % 2 == 0 {
                CursorIcon::Pointer
            } else {
                CursorIcon::Text
            };
            cell.write(cursor(icon));
        }
        host.join().expect("the host took the last write");
    }
}

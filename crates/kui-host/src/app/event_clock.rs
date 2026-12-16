//! The OS time of an input event.
//!
//! winit 0.30 reports no event time. On macOS it runs the application's
//! handler synchronously from inside AppKit's dispatch of the event it
//! translates (winit `app_state.rs`, `maybe_queue_event`), so
//! `NSApplication.currentEvent` is that event while the handler runs. The
//! clock reads it, checks that its type can have produced the winit event,
//! and maps `NSEvent.timestamp` (seconds since boot, on
//! `CACurrentMediaTime`'s clock) onto `Instant` through kui-frame's
//! `HostClock`. Anything it cannot trust falls back to the receive time, and
//! both cases are counted (`crate::metrics::input_stamp_counts`). Every
//! stamp also carries the receive time (`EventTimestamp::received`), on
//! which the frame scheduler schedules the input.
//!
//! winit queues a handler for later when the handler is already running (a
//! re-entrant dispatch); the current event can then be a newer one of the
//! same type. The age bound and the order bound keep such a stamp within
//! `MAX_OS_EVENT_AGE` before its receipt and never before the previous
//! stamp. Focus changes and file drops have no OS event time: AppKit
//! delivers them as notifications or drag callbacks. A focus change is
//! stamped with its receipt ([`EventClock::receipt`]), which is not counted
//! but takes part in the order bound. So a click that focuses the window,
//! which AppKit dispatches after the focus change, is raised to that
//! receipt: its latency reads short by the dispatch delay. Its `received`,
//! which scheduling uses, is untouched.

use std::time::{Duration, Instant};

use crate::input::{EventTimestamp, KeyTime};

/// The oldest an OS event time may be, relative to its receipt, before the
/// clock uses the receipt instead (estimate: far above AppKit's dispatch
/// delay, far below a stall a user would notice).
pub(crate) const MAX_OS_EVENT_AGE: Duration = Duration::from_millis(250);

// Raw `NSEventType` values (objc2-app-kit 0.3.2, `NSEvent.rs:21-84`).
const LEFT_MOUSE_DOWN: u64 = 1;
const RIGHT_MOUSE_UP: u64 = 4;
const RIGHT_MOUSE_DRAGGED: u64 = 7;
const MOUSE_ENTERED: u64 = 8;
const MOUSE_EXITED: u64 = 9;
const KEY_DOWN: u64 = 10;
const KEY_UP: u64 = 11;
const FLAGS_CHANGED: u64 = 12;
const ROTATE: u64 = 18;
const SCROLL_WHEEL: u64 = 22;
const OTHER_MOUSE_DOWN: u64 = 25;
const OTHER_MOUSE_UP: u64 = 26;
const OTHER_MOUSE_DRAGGED: u64 = 27;
const MAGNIFY: u64 = 30;
const SMART_MAGNIFY: u64 = 32;

/// The winit callback being stamped, which decides the `NSEvent` types that
/// may back it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsInputKind {
    /// `CursorMoved`: winit's `mouse_motion` runs inside the move, drag,
    /// button, wheel, magnify, smart-magnify and rotate handlers.
    Pointer,
    /// `MouseInput`.
    Button,
    /// `MouseWheel`.
    Wheel,
    /// `PinchGesture`.
    Magnify,
    /// `CursorEntered`.
    Entered,
    /// `CursorLeft`.
    Exited,
    /// `KeyboardInput`, a modifier key's from `flagsChanged:` included.
    Key,
    /// `ModifiersChanged`: winit's `update_modifiers` runs inside the key,
    /// flags-changed, button, motion and wheel handlers, so a modifier
    /// changed while the window was not key arrives with the next move.
    Modifiers,
    /// `Ime`: AppKit calls `setMarkedText:` and `insertText:` from
    /// `keyDown:`.
    Ime,
}

impl OsInputKind {
    /// Whether an `NSEvent` of this raw type can back this callback.
    pub const fn accepts(self, ns_event_type: u64) -> bool {
        match self {
            Self::Pointer => matches!(
                ns_event_type,
                LEFT_MOUSE_DOWN..=RIGHT_MOUSE_DRAGGED
                    | ROTATE
                    | SCROLL_WHEEL
                    | OTHER_MOUSE_DOWN..=OTHER_MOUSE_DRAGGED
                    | MAGNIFY
                    | SMART_MAGNIFY
            ),
            Self::Button => matches!(
                ns_event_type,
                LEFT_MOUSE_DOWN..=RIGHT_MOUSE_UP | OTHER_MOUSE_DOWN | OTHER_MOUSE_UP
            ),
            Self::Wheel => ns_event_type == SCROLL_WHEEL,
            Self::Magnify => ns_event_type == MAGNIFY,
            Self::Entered => ns_event_type == MOUSE_ENTERED,
            Self::Exited => ns_event_type == MOUSE_EXITED,
            Self::Key => matches!(ns_event_type, KEY_DOWN | KEY_UP | FLAGS_CHANGED),
            Self::Modifiers => {
                Self::Key.accepts(ns_event_type) || Self::Pointer.accepts(ns_event_type)
            }
            Self::Ime => ns_event_type == KEY_DOWN,
        }
    }
}

/// The event AppKit is dispatching, as far as the clock needs it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OsEvent {
    /// `NSEvent.type`, raw.
    pub ns_event_type: u64,
    /// `NSEvent.timestamp`: seconds since boot.
    pub timestamp_s: f64,
}

/// Stamps input with the OS event time. One per host, on the main thread.
#[derive(Debug, Default)]
pub struct EventClock {
    /// The newest stamp given, so stamps never go backwards.
    last: Option<Instant>,
    /// The host-time pair, resampled once it is stale.
    #[cfg(target_os = "macos")]
    host: Option<kui_frame::vsync::macos::host_time::HostClock>,
}

impl EventClock {
    /// A clock with no stamp yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stamp the input winit is delivering now.
    pub fn stamp(&mut self, kind: OsInputKind) -> EventTimestamp {
        #[cfg(target_os = "macos")]
        let os = current_event();
        #[cfg(not(target_os = "macos"))]
        let os = None;
        self.stamp_os(kind, os)
    }

    /// Stamp input that a key-down raised whose OS time the caller holds
    /// (the text view keeps the key-down it offers to the menu): as
    /// [`Self::stamp`] with that key-down current, but reading no current
    /// event. `kind` is checked against a key-down.
    pub fn stamp_key(&mut self, kind: OsInputKind, at: KeyTime) -> EventTimestamp {
        let os = OsEvent {
            ns_event_type: KEY_DOWN,
            timestamp_s: at.secs(),
        };
        self.stamp_os(kind, Some(os))
    }

    /// [`Self::stamp_with`] at the receipt, with the host clock's mapping.
    fn stamp_os(&mut self, kind: OsInputKind, os: Option<OsEvent>) -> EventTimestamp {
        let received = Instant::now();
        #[cfg(target_os = "macos")]
        {
            use kui_frame::vsync::macos::host_time::secs_to_host_ns;
            let host = self.host_clock(received);
            self.stamp_with(kind, os, received, |seconds| {
                host.to_instant(secs_to_host_ns(seconds))
            })
        }
        #[cfg(not(target_os = "macos"))]
        self.stamp_with(kind, os, received, |_| received)
    }

    /// Stamp input with no OS event behind it (a focus change) with its
    /// receipt. It is counted neither as an OS stamp nor as a fallback, but
    /// it is in the order bound: input stamped after it is never earlier.
    pub fn receipt(&mut self) -> EventTimestamp {
        let mut stamp = EventTimestamp::now();
        // Never before the previous stamp, as in `stamp_with`. Every earlier
        // stamp was at or before its own receipt and `Instant` never goes
        // back, so this raises nothing today.
        stamp.instant = self
            .last
            .map_or(stamp.instant, |last| stamp.instant.max(last));
        self.last = Some(stamp.instant);
        stamp
    }

    /// The decision, with the AppKit read and the clock mapping injected.
    pub(crate) fn stamp_with(
        &mut self,
        kind: OsInputKind,
        os: Option<OsEvent>,
        received: Instant,
        to_instant: impl FnOnce(f64) -> Instant,
    ) -> EventTimestamp {
        // A non-finite time is refused here, before the mapping can give it
        // an instant that passes the age bound.
        let mapped = os
            .filter(|event| {
                kind.accepts(event.ns_event_type)
                    && event.timestamp_s.is_finite()
                    && event.timestamp_s > 0.0
            })
            .map(|event| to_instant(event.timestamp_s));
        let os_at = mapped.filter(|at| {
            *at <= received && received.saturating_duration_since(*at) <= MAX_OS_EVENT_AGE
        });
        crate::metrics::note_input_stamp(os_at.is_some());
        let at = os_at.unwrap_or(received);
        // Never before the previous stamp: event order and time order agree.
        let at = self.last.map_or(at, |last| at.max(last));
        self.last = Some(at);
        // The receipt rides along: the frame scheduler schedules on it.
        let stamp = EventTimestamp::from_os(at, received);
        // Frame records keep why the time is or is not the OS time; what
        // the framework schedules and measures on stays `at`.
        #[cfg(feature = "metrics")]
        let stamp = stamp.with_os_stamp(os_stamp(mapped, os_at.is_some(), received));
        stamp
    }

    #[cfg(target_os = "macos")]
    fn host_clock(&mut self, now: Instant) -> kui_frame::vsync::macos::host_time::HostClock {
        use kui_frame::vsync::macos::host_time::HostClock;
        match self.host {
            Some(clock) if !clock.is_stale(now) => clock,
            _ => {
                let clock = HostClock::sample();
                self.host = Some(clock);
                clock
            }
        }
    }
}

/// What a frame record keeps of the OS time the clock had: `mapped` is the
/// converted time of an event that can back the input, `trusted` whether
/// the clock used it.
#[cfg(feature = "metrics")]
fn os_stamp(
    mapped: Option<Instant>,
    trusted: bool,
    received: Instant,
) -> crate::input::event::OsStamp {
    use kui_frame::timings::{MAX_OS_FUTURE_SKEW, OsEventTime};

    let Some(at) = mapped else {
        return crate::input::event::OsStamp {
            cause: OsEventTime::Unmatched,
            unused: None,
        };
    };
    let cause = if trusted {
        OsEventTime::Os
    } else if at > received {
        if at.duration_since(received) <= MAX_OS_FUTURE_SKEW {
            OsEventTime::FutureSkew
        } else {
            OsEventTime::Rejected
        }
    } else {
        OsEventTime::Stale
    };
    crate::input::event::OsStamp {
        cause,
        unused: (!trusted).then_some(at),
    }
}

/// The event AppKit is dispatching on this thread; `None` off the main
/// thread or between events.
#[cfg(target_os = "macos")]
fn current_event() -> Option<OsEvent> {
    let mtm = objc2_06::MainThreadMarker::new()?;
    let event = objc2_app_kit_03::NSApplication::sharedApplication(mtm).currentEvent()?;
    Some(OsEvent {
        ns_event_type: u64::try_from(event.r#type().0).ok()?,
        timestamp_s: event.timestamp(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use super::{EventClock, MAX_OS_EVENT_AGE, OsEvent, OsInputKind};
    use crate::input::EventTimestamp;

    const MOUSE_MOVED: u64 = 5;
    const KEY_DOWN: u64 = 10;

    /// Held by every test that may count an OS stamp, so a test that reads
    /// the process-wide counts under it sees no OS stamp but its own.
    static OS_STAMPS: Mutex<()> = Mutex::new(());

    fn counting_os_stamps() -> MutexGuard<'static, ()> {
        OS_STAMPS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A receipt safely after the FrameTimings epoch (`now` pins it).
    fn receipt() -> Instant {
        EventTimestamp::now().instant + Duration::from_millis(500)
    }

    fn moved(at_s: f64) -> OsEvent {
        OsEvent {
            ns_event_type: MOUSE_MOVED,
            timestamp_s: at_s,
        }
    }

    /// `NSEvent.timestamp` counts seconds since boot on the clock
    /// `NSProcessInfo.systemUptime` reads. The clock maps it through
    /// `HostClock`, which reads `CACurrentMediaTime`. If both read one
    /// clock, an uptime read lies inside a bracket of two media-time reads,
    /// give or take the 1 ms the rounding and the call cost allow.
    #[cfg(target_os = "macos")]
    #[test]
    fn system_uptime_and_media_time_share_one_clock() {
        use kui_frame::vsync::macos::host_time::{host_now_ns, secs_to_host_ns};
        use objc2_foundation_03::NSProcessInfo;

        const SLACK_NS: u64 = 1_000_000;
        let before = host_now_ns();
        let uptime = secs_to_host_ns(NSProcessInfo::processInfo().systemUptime());
        let after = host_now_ns();
        assert!(
            uptime + SLACK_NS >= before && uptime <= after + SLACK_NS,
            "systemUptime {uptime} ns outside the media-time bracket [{before}, {after}] ns"
        );
    }

    #[test]
    fn a_matching_event_is_stamped_with_its_os_time() {
        let _os = counting_os_stamps();
        let received = receipt();
        let os_at = received - Duration::from_millis(2);
        let stamp =
            EventClock::new()
                .stamp_with(OsInputKind::Pointer, Some(moved(10.0)), received, |_| os_at);
        assert_eq!(stamp.instant, os_at);
        assert_eq!(stamp.received, received, "the receipt rides along");
    }

    /// A frame record learns why an event time is not the OS time, and the
    /// OS time the clock did not use; what the framework gets is unchanged.
    #[cfg(feature = "metrics")]
    #[test]
    fn the_stamp_keeps_why_the_os_time_was_not_used() {
        use kui_frame::timings::OsEventTime;

        let _os = counting_os_stamps();
        let received = receipt();
        let stamp_at = |os_at: Instant| {
            EventClock::new()
                .stamp_with(OsInputKind::Pointer, Some(moved(10.0)), received, |_| os_at)
        };
        let trusted = stamp_at(received - Duration::from_millis(2));
        assert_eq!(trusted.os_stamp().cause, OsEventTime::Os);
        assert_eq!(trusted.os_stamp().unused, None);
        let skewed_at = received + Duration::from_micros(400);
        let skewed = stamp_at(skewed_at);
        assert_eq!(skewed.instant, received, "the framework gets the receipt");
        assert_eq!(skewed.os_stamp().cause, OsEventTime::FutureSkew);
        assert_eq!(skewed.os_stamp().unused, Some(skewed_at));
        let future = stamp_at(received + Duration::from_millis(3));
        assert_eq!(future.instant, received);
        assert_eq!(future.os_stamp().cause, OsEventTime::Rejected);
        let stale_at = received - MAX_OS_EVENT_AGE - Duration::from_millis(40);
        let stale = stamp_at(stale_at);
        assert_eq!(stale.instant, received, "behaviour keeps the receipt");
        assert_eq!(stale.os_stamp().cause, OsEventTime::Stale);
        assert_eq!(stale.os_stamp().unused, Some(stale_at), "the age is kept");
        let unmatched =
            EventClock::new().stamp_with(OsInputKind::Pointer, None, received, |_| received);
        assert_eq!(unmatched.os_stamp().cause, OsEventTime::Unmatched);
        assert_eq!(
            EventTimestamp::now().os_stamp().cause,
            OsEventTime::Injected
        );
    }

    #[test]
    fn a_mismatched_type_falls_back_to_the_receive_time() {
        let received = receipt();
        let stamp =
            EventClock::new().stamp_with(OsInputKind::Key, Some(moved(10.0)), received, |_| {
                received - Duration::from_millis(2)
            });
        assert_eq!(
            stamp.instant, received,
            "a key is never stamped from a mouse event"
        );
    }

    #[test]
    fn no_current_event_falls_back_to_the_receive_time() {
        let received = receipt();
        let stamp = EventClock::new().stamp_with(OsInputKind::Pointer, None, received, |_| {
            unreachable!("no event, no mapping")
        });
        assert_eq!(stamp.instant, received);
        assert_eq!(stamp.received, received);
    }

    #[test]
    fn a_non_positive_or_non_finite_time_falls_back() {
        // The mapping gives every time a plausible instant, as `HostClock`
        // gives its anchor to a host time it cannot place: the clock must
        // refuse such a time itself.
        let received = receipt();
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let stamp = EventClock::new().stamp_with(
                OsInputKind::Pointer,
                Some(moved(bad)),
                received,
                |_| received - Duration::from_millis(2),
            );
            assert_eq!(stamp.instant, received, "{bad}");
        }
    }

    #[test]
    fn an_os_time_after_the_receipt_falls_back() {
        let received = receipt();
        let stamp =
            EventClock::new().stamp_with(OsInputKind::Pointer, Some(moved(10.0)), received, |_| {
                received + Duration::from_millis(1)
            });
        assert_eq!(
            stamp.instant, received,
            "a mapping error never moves an event later"
        );
    }

    #[test]
    fn an_os_time_older_than_the_bound_falls_back() {
        let _os = counting_os_stamps();
        let received = receipt();
        let stamp =
            EventClock::new().stamp_with(OsInputKind::Pointer, Some(moved(10.0)), received, |_| {
                received - MAX_OS_EVENT_AGE - Duration::from_millis(1)
            });
        assert_eq!(stamp.instant, received);
        let at_bound =
            EventClock::new().stamp_with(OsInputKind::Pointer, Some(moved(10.0)), received, |_| {
                received - MAX_OS_EVENT_AGE
            });
        assert_eq!(
            at_bound.instant,
            received - MAX_OS_EVENT_AGE,
            "the bound itself is kept"
        );
    }

    #[test]
    fn stamps_never_go_backwards() {
        let _os = counting_os_stamps();
        let received = receipt();
        let mut clock = EventClock::new();
        let first = clock.stamp_with(OsInputKind::Pointer, Some(moved(10.0)), received, |_| {
            received - Duration::from_millis(1)
        });
        let second = clock.stamp_with(OsInputKind::Pointer, Some(moved(9.0)), received, |_| {
            received - Duration::from_millis(3)
        });
        assert_eq!(
            second.instant, first.instant,
            "event order and time order agree"
        );
        assert_eq!(second.received, received, "the receipt is not raised");
        assert!(second.tick > first.tick);
    }

    #[test]
    fn the_accepted_types_follow_winits_handlers() {
        // NSEventType values, objc2-app-kit 0.3.2 `NSEvent.rs:21-84`. winit
        // 0.30.13 calls `mouse_motion` from the button, move, drag, wheel,
        // magnify, rotate (18) and smart-magnify (32) handlers.
        let pointer: Vec<u64> = (0..=40)
            .filter(|t| OsInputKind::Pointer.accepts(*t))
            .collect();
        assert_eq!(
            pointer,
            vec![1, 2, 3, 4, 5, 6, 7, 18, 22, 25, 26, 27, 30, 32]
        );
        let button: Vec<u64> = (0..=40)
            .filter(|t| OsInputKind::Button.accepts(*t))
            .collect();
        assert_eq!(button, vec![1, 2, 3, 4, 25, 26]);
        let key: Vec<u64> = (0..=40).filter(|t| OsInputKind::Key.accepts(*t)).collect();
        assert_eq!(key, vec![10, 11, 12]);
        let modifiers: Vec<u64> = (0..=40)
            .filter(|t| OsInputKind::Modifiers.accepts(*t))
            .collect();
        assert_eq!(
            modifiers,
            vec![1, 2, 3, 4, 5, 6, 7, 10, 11, 12, 18, 22, 25, 26, 27, 30, 32]
        );
        for (kind, only) in [
            (OsInputKind::Wheel, 22),
            (OsInputKind::Magnify, 30),
            (OsInputKind::Entered, 8),
            (OsInputKind::Exited, 9),
            (OsInputKind::Ime, KEY_DOWN),
        ] {
            let accepted: Vec<u64> = (0..=40).filter(|t| kind.accepts(*t)).collect();
            assert_eq!(accepted, vec![only], "{kind:?}");
        }
    }

    /// A receipt stamp is its receipt, and an OS time before it, on the
    /// next input, is raised to it: a click that focuses the window is not
    /// stamped before the focus change.
    #[test]
    fn a_receipt_bounds_the_next_stamp() {
        let _os = counting_os_stamps();
        let mut clock = EventClock::new();
        let focus = clock.receipt();
        assert_eq!(focus.instant, focus.received);
        let mouse_down = OsEvent {
            ns_event_type: 1,
            timestamp_s: 10.0,
        };
        let received = focus.instant + Duration::from_millis(1);
        let stamp = clock.stamp_with(OsInputKind::Button, Some(mouse_down), received, |_| {
            focus.instant - Duration::from_micros(300)
        });
        assert_eq!(stamp.instant, focus.instant);
        assert_eq!(stamp.received, received);
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn each_stamp_is_counted_as_os_or_fallback() {
        // The counters are process-wide and other tests stamp in parallel,
        // so only lower bounds hold.
        let _os = counting_os_stamps();
        let before = crate::metrics::input_stamp_counts();
        let received = receipt();
        let mut clock = EventClock::new();
        clock.stamp_with(OsInputKind::Pointer, Some(moved(10.0)), received, |_| {
            received - Duration::from_millis(1)
        });
        clock.stamp_with(OsInputKind::Pointer, None, received, |_| received);
        let after = crate::metrics::input_stamp_counts();
        assert!(after.os > before.os);
        assert!(after.fallback > before.fallback);
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn a_non_finite_time_is_counted_as_a_fallback() {
        // Other tests count fallbacks in parallel, but OS stamps only under
        // the lock held here.
        let _os = counting_os_stamps();
        let received = receipt();
        let before = crate::metrics::input_stamp_counts();
        let mut clock = EventClock::new();
        for bad in [f64::INFINITY, f64::NAN] {
            clock.stamp_with(OsInputKind::Pointer, Some(moved(bad)), received, |_| {
                received - Duration::from_millis(2)
            });
        }
        let after = crate::metrics::input_stamp_counts();
        assert_eq!(after.os, before.os, "neither is an OS stamp");
        assert!(after.fallback >= before.fallback + 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn off_the_main_thread_there_is_no_current_event() {
        // Test threads are never the process's main thread.
        assert_eq!(super::current_event(), None);
    }

    /// A key-down's time the caller holds stamps as the current event's
    /// would, off the main thread too: 5 ms before now reads 5 ms before
    /// the receipt. A time that is none falls back to the receipt, and the
    /// order bound holds across both. A stop of the test process between
    /// the key's time and its stamp ages the time past the bound, and the
    /// stamp falls back to the receipt: a try whose stamp was read long
    /// after it began is made again, on a fresh clock.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_held_key_time_stamps_with_no_current_event() {
        /// Tries made before the test gives up on one not stopped.
        const TRIES: u32 = 20;
        use kui_frame::vsync::macos::host_time::host_now_ns;

        use crate::input::{EventTimestamp, KeyTime};
        let _os = counting_os_stamps();
        // With `metrics` (the workspace's runs unify it on), an OS time
        // before the FrameTimings epoch is raised to it, and the first
        // stamp made pins the epoch. Pin it first, then wait past the key's
        // 5 ms offset, so the key's time is after it in a fresh process.
        let _ = EventTimestamp::now();
        std::thread::sleep(Duration::from_millis(10));
        let mut tries = 0;
        let (mut clock, at, stamp) = loop {
            assert!(tries < TRIES, "every try of {TRIES} was stopped");
            tries += 1;
            let mut clock = EventClock::new();
            let began = Instant::now();
            let at = KeyTime::from_secs(host_now_ns() as f64 / 1e9 - 0.005);
            let stamp = clock.stamp_key(OsInputKind::Key, at);
            if stamp.received.saturating_duration_since(began) < Duration::from_millis(100) {
                break (clock, at, stamp);
            }
        };
        let early = stamp.received.saturating_duration_since(stamp.instant);
        assert!(
            early >= Duration::from_millis(4) && early <= MAX_OS_EVENT_AGE,
            "the key's OS time, {early:?} before its receipt"
        );
        let none = clock.stamp_key(OsInputKind::Ime, KeyTime::from_secs(f64::NAN));
        assert_eq!(none.instant, none.received, "no time: the receipt");
        assert_eq!(KeyTime::from_secs(-1.0), KeyTime::default());
        let pointer = clock.stamp_key(OsInputKind::Pointer, at);
        assert_eq!(
            pointer.instant, pointer.received,
            "a key-down backs no pointer input"
        );
    }
}

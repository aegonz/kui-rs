//! The user's alert sound, played off the main thread (macOS; F-565 in
//! the follow-up list).
//!
//! AppKit's `NSBeep` cost 97-180 us of the main thread per call in a window
//! (w-1, w-2), 1.6-4 ms for the first. With its default alert type it does
//! one thing: `AudioServicesPlayAlertSound(kSystemSoundID_UserPreferredAlert)`,
//! which is `AudioServicesPlayAlertSoundWithCompletion` with no completion
//! (read from the running system's code, macOS 27.2). The time is
//! AudioToolbox's client work before its asynchronous XPC send to the
//! system sound server, so calling it directly on the main thread saves
//! nothing (116-126 us headless).
//!
//! So the host makes that same call on a thread of its own, `kui-alert`
//! ([`Alert`]): the main thread adds one to the plays owed and unparks the
//! thread (about 3 us headless, half a GCD queue's submit), and the call's
//! first-time connection set-up lands on that thread too. The thread runs
//! at user-initiated QoS, the class `kui_frame::qos` gives worker threads a
//! user waits on that run no frame: below the main thread and the frame
//! threads (user-interactive), so a play never competes with a frame. The
//! header documents no thread rule for the call; that it is safe off the
//! main thread is read from its code (its client state is under
//! AudioToolbox's own locks), not documented.
//!
//! What the user hears and sees is meant to stay as `NSBeep` gave it: the
//! call is the one `NSBeep` makes, so the sound server, not this code,
//! picks the sound, the alert volume and the output device and applies Do
//! Not Disturb, and AudioToolbox draws the "Flash the screen when an alert
//! sound occurs" flash on its own connection's queue, whichever thread
//! asked. That parity is read from the code `NSBeep` runs, not heard or
//! seen: the window check F-565 owes is its proof. One play per ask, in
//! order, as `NSBeep` played one per call; nothing here coalesces a burst
//! (the host's merge of the beeps owed between two takes,
//! `HostCalls::merge`, is unchanged). The thread is made on the first beep
//! and parks between beeps: no work and no wake-ups while idle.
//!
//! The sound is a seam ([`AlertSound`]), so tests count plays without a
//! sound; in this crate's tests the C call itself is a recorder, so they
//! reach `system_beep` and the sound ID without a beep. When the OS refuses
//! the thread (`std::thread::Builder::spawn` fails), the play runs on the
//! caller's thread, as `NSBeep` did: a beep is never lost.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, Thread};
use std::time::Instant;

use objc2_06::rc::autoreleasepool;

/// `kSystemSoundID_UserPreferredAlert` (`AudioToolbox/AudioServices.h`):
/// the alert sound the user chose in System Settings.
const USER_PREFERRED_ALERT: u32 = 0x1000;

// The C call that plays an alert sound: AudioToolbox's in an app; in this
// crate's tests a recorder that plays nothing (`tests::record_alert_sound`),
// and AudioToolbox is not linked.
#[cfg(not(test))]
#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    /// Plays `sound` "with alert sound behavior" (`AudioServices.h`, macOS
    /// 10.11+); `completion` is a nullable block, NULL here.
    fn AudioServicesPlayAlertSoundWithCompletion(sound: u32, completion: *const c_void);
}
#[cfg(not(test))]
use AudioServicesPlayAlertSoundWithCompletion as play_alert_sound;
#[cfg(test)]
use tests::record_alert_sound as play_alert_sound;

/// What plays one alert sound: the user's alert in an app ([`UserAlert`]),
/// a counter in tests. The alert's thread calls it.
pub(crate) trait AlertSound: Send + Sync + 'static {
    /// Play the sound once. May wait on the sound server; never on the
    /// main thread unless the alert has no thread.
    fn play(&self);
}

/// The user's alert sound, through System Sound Services: the call
/// `NSBeep` makes.
pub(crate) struct UserAlert;

impl AlertSound for UserAlert {
    fn play(&self) {
        // The alert's thread has no autorelease pool of its own: this one
        // drains what the call autoreleases there, AudioToolbox's one-time
        // client set-up on the first play included.
        autoreleasepool(|_| {
            // SAFETY: a plain C call with a system sound ID and a NULL
            // block, which the header allows (`inCompletionBlock` is
            // `__nullable`). AudioToolbox keeps its client state under its
            // own locks (read from its code; the header says nothing about
            // threads), and the alert's thread makes one call at a time.
            unsafe { play_alert_sound(USER_PREFERRED_ALERT, std::ptr::null()) }
        });
    }
}

/// A sound, the plays owed and the thread that plays them, off the caller's
/// thread.
pub(crate) struct Alert<S> {
    sound: S,
    /// Asks not yet taken by the thread. The caller adds, the thread takes
    /// them all at once.
    owed: AtomicU32,
    /// Plays that have returned (the thread's count; tests read it).
    played: AtomicU32,
    /// The thread, `None` when the OS refused it.
    thread: OnceLock<Option<Thread>>,
}

impl<S: AlertSound> Alert<S> {
    /// `sound`, played on a thread of its own, made by the first ask.
    pub(crate) const fn new(sound: S) -> Self {
        Self {
            sound,
            owed: AtomicU32::new(0),
            played: AtomicU32::new(0),
            thread: OnceLock::new(),
        }
    }

    /// `sound` with no thread: the fallback, which plays on the caller.
    #[cfg(test)]
    fn inline(sound: S) -> Self {
        let alert = Self::new(sound);
        let _ = alert.thread.set(None);
        alert
    }

    /// Any thread (the main thread in an app): play the sound once. With a
    /// thread, owe it one more play and wake it, without waiting for the
    /// sound; with none, play here. Returns whether the play left the
    /// caller. Allocates nothing after the first ask, which makes the
    /// thread.
    pub(crate) fn ask(&'static self) -> bool {
        let Some(thread) = self.thread.get_or_init(|| self.spawn()) else {
            self.play();
            return false;
        };
        // Count, then wake. Release: the thread's swap (Acquire) sees the
        // ask. Woken before the count, the thread could swap nothing owed
        // and park again, and the play would wait for the next ask (a lost
        // wake-up); `an_ask_counts_before_it_wakes` pins the order. A play
        // owed while the thread plays is taken by its next swap, before it
        // parks.
        self.owed.fetch_add(1, Ordering::Release);
        self.wake(thread);
        true
    }

    /// Wake the alert's thread: an ask's last step, after its count. In
    /// this crate's tests it also notes, on the asking thread, the plays
    /// owed at the wake (one thread-local write), so a test can read the
    /// order.
    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "the tests' probe reads the count")
    )]
    fn wake(&self, thread: &Thread) {
        #[cfg(test)]
        tests::note_wake(self.owed.load(Ordering::Relaxed));
        thread.unpark();
    }

    /// The alert's thread, parked until a play is owed; `None` (logged)
    /// when the OS refuses it.
    fn spawn(&'static self) -> Option<Thread> {
        let spawned = thread::Builder::new()
            .name("kui-alert".to_owned())
            .spawn(move || self.serve());
        match spawned {
            Ok(handle) => Some(handle.thread().clone()),
            Err(error) => {
                tracing::warn!(%error, "no alert thread: the alert sound plays on the caller");
                None
            }
        }
    }

    /// The thread's loop: take every play owed, play each, park when none
    /// is. A spurious unpark finds nothing owed and parks again.
    fn serve(&self) {
        // User-initiated, `kui_frame::qos`'s class for a worker that runs
        // no frame: below the main thread and the frame threads
        // (user-interactive), above utility, so the play never competes
        // with a frame and is not late under load. A failure leaves the
        // default class; the sound still plays.
        // `the_alert_thread_plays_at_user_initiated_qos` reads it.
        let _ = kui_frame::qos::set_current_thread_user_initiated();
        loop {
            let owed = self.owed.swap(0, Ordering::Acquire);
            if owed == 0 {
                thread::park();
                continue;
            }
            for _ in 0..owed {
                self.play();
            }
            self.played.fetch_add(owed, Ordering::Release);
        }
    }

    /// Play once, timed at debug level (a build that compiles debug events
    /// out reads no clock).
    fn play(&self) {
        if !tracing::enabled!(tracing::Level::DEBUG) {
            self.sound.play();
            return;
        }
        let start = Instant::now();
        self.sound.play();
        tracing::debug!(
            micros = start.elapsed().as_micros(),
            "the alert sound's call returned"
        );
    }

    /// Wait until `count` plays have returned in all, for at most `limit`
    /// of counted time (`kui_frame::counted`; tests). Returns the plays
    /// that have returned.
    #[cfg(test)]
    fn wait_played(&self, count: u32, limit: std::time::Duration) -> u32 {
        kui_frame::counted::until(limit, || self.played.load(Ordering::Acquire) >= count);
        self.played.load(Ordering::Acquire)
    }
}

/// The process's alert: the user's sound on the `kui-alert` thread, made on
/// the first beep.
pub(crate) fn system() -> &'static Alert<UserAlert> {
    static SYSTEM: Alert<UserAlert> = Alert::new(UserAlert);
    &SYSTEM
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
    use std::thread::ThreadId;
    use std::time::Duration;

    use kui_frame::counted;

    use super::*;

    /// How long a test waits for a play at most, and a gated play holds at
    /// most, in counted time ([`counted`]): a stop of the test process
    /// does not spend it, and only a failing run waits it out.
    const LIMIT: Duration = Duration::from_mins(1);

    thread_local! {
        /// The wakes this thread's asks made, and the plays owed at the
        /// last one ([`Alert::wake`]'s probe).
        static WAKES: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
    }

    /// [`Alert::wake`]'s probe, on the asking thread: count the wake and
    /// keep the plays owed at it.
    pub(super) fn note_wake(owed: u32) {
        WAKES.set((WAKES.get().0 + 1, owed));
    }

    /// The sound IDs [`UserAlert`] asked for in this crate's tests, each
    /// with whether its completion block was NULL.
    static ALERT_SOUNDS: Mutex<Vec<(u32, bool)>> = Mutex::new(Vec::new());

    /// `AudioServicesPlayAlertSoundWithCompletion` in this crate's tests:
    /// records the call and plays nothing.
    ///
    /// # Safety
    ///
    /// None needed: `completion` is only compared with NULL.
    pub(super) unsafe extern "C" fn record_alert_sound(sound: u32, completion: *const c_void) {
        ALERT_SOUNDS
            .lock()
            .unwrap()
            .push((sound, completion.is_null()));
    }

    /// Counts its plays and sends the thread each ran on. No sound.
    struct Counting {
        plays: AtomicU32,
        ran_on: Sender<ThreadId>,
    }

    impl AlertSound for Counting {
        fn play(&self) {
            self.plays.fetch_add(1, Ordering::Relaxed);
            let _ = self.ran_on.send(thread::current().id());
        }
    }

    /// A leaked alert over a fresh counter, with a thread or not, and the
    /// receiver of its plays' threads.
    fn counting(threaded: bool) -> (&'static Alert<Counting>, Receiver<ThreadId>) {
        let (tx, rx) = mpsc::channel();
        let sound = Counting {
            plays: AtomicU32::new(0),
            ran_on: tx,
        };
        let alert = if threaded {
            Alert::new(sound)
        } else {
            Alert::inline(sound)
        };
        (Box::leak(Box::new(alert)), rx)
    }

    /// Holds its play until the test opens the gate (or drops it), or for
    /// `LIMIT` at most, then reports the thread it ran on.
    struct Gated {
        gate: Mutex<Receiver<()>>,
        ran_on: Sender<ThreadId>,
    }

    impl AlertSound for Gated {
        fn play(&self) {
            let gate = self.gate.lock().unwrap();
            counted::until(LIMIT, || {
                !matches!(gate.try_recv(), Err(TryRecvError::Empty))
            });
            drop(gate);
            let _ = self.ran_on.send(thread::current().id());
        }
    }

    /// One ask plays the sound exactly once, off the caller: what a refusal
    /// (`TextView::beep`) or a command nothing answered (`WindowCalls::beep`)
    /// asks of the host through `system_beep`.
    #[test]
    fn one_ask_plays_once() {
        let (alert, ran_on) = counting(true);
        assert!(alert.ask(), "the play left the caller");
        assert_eq!(alert.wait_played(1, LIMIT), 1, "one ask, one play");
        assert_eq!(alert.sound.plays.load(Ordering::Relaxed), 1);
        assert_eq!(alert.owed.load(Ordering::Acquire), 0, "none still owed");
        let thread = ran_on.try_recv().expect("the play reported its thread");
        assert_ne!(thread, thread::current().id(), "played off the caller");
    }

    /// The ask returns while the sound is still playing: the caller's part is
    /// the count and the wake alone. The play is held until the gate opens
    /// (or `LIMIT` of counted time), so an ask that waited for it would
    /// return with it played.
    #[test]
    fn an_ask_does_not_wait_for_the_sound() {
        let (open, gate) = mpsc::channel();
        let (tx, ran_on) = mpsc::channel();
        let alert: &'static Alert<Gated> = Box::leak(Box::new(Alert::new(Gated {
            gate: Mutex::new(gate),
            ran_on: tx,
        })));
        // The first ask makes the thread, and its play goes through: the
        // timed ask is a later one, as the host's every beep after its first.
        open.send(()).unwrap();
        assert!(alert.ask());
        assert_eq!(alert.wait_played(1, LIMIT), 1, "the first play returned");
        assert!(alert.ask(), "the play left the caller");
        assert_eq!(
            alert.played.load(Ordering::Acquire),
            1,
            "the ask returned with its play still held"
        );
        open.send(()).unwrap();
        assert_eq!(
            alert.wait_played(2, LIMIT),
            2,
            "the held play ran once let go"
        );
        for thread in ran_on.try_iter() {
            assert_ne!(
                thread,
                thread::current().id(),
                "the play ran off the caller"
            );
        }
    }

    /// With no thread the play runs on the caller, once, before the ask
    /// returns: the fallback never loses a beep.
    #[test]
    fn with_no_thread_the_caller_plays_once() {
        let (alert, ran_on) = counting(false);
        assert!(!alert.ask(), "played on the caller");
        assert_eq!(
            alert.sound.plays.load(Ordering::Relaxed),
            1,
            "played before the ask returned"
        );
        assert_eq!(
            ran_on.try_recv(),
            Ok(thread::current().id()),
            "on the caller"
        );
        assert_eq!(ran_on.try_recv(), Err(mpsc::TryRecvError::Empty), "once");
    }

    /// A burst of asks plays one sound per ask: no coalescing and no loss,
    /// as `NSBeep` played one per call.
    #[test]
    fn a_burst_plays_one_sound_per_ask() {
        let (alert, ran_on) = counting(true);
        for _ in 0..5 {
            assert!(alert.ask());
        }
        assert_eq!(alert.wait_played(5, LIMIT), 5);
        assert_eq!(alert.sound.plays.load(Ordering::Relaxed), 5);
        assert_eq!(alert.owed.load(Ordering::Acquire), 0, "none still owed");
        assert_eq!(ran_on.try_iter().count(), 5);
    }

    /// An ask counts the play before it wakes the thread. Woken first, the
    /// thread could find nothing owed, park again and leave the play until
    /// the next ask: a lost wake-up that timing alone rarely shows. Here
    /// the thread is held inside a play, so it cannot take the count, and
    /// the wake's probe reads the plays owed at the wake: no race decides
    /// the result.
    #[test]
    fn an_ask_counts_before_it_wakes() {
        let (open, gate) = mpsc::channel();
        let (ran_on, _) = mpsc::channel();
        let alert: &'static Alert<Gated> = Box::leak(Box::new(Alert::new(Gated {
            gate: Mutex::new(gate),
            ran_on,
        })));
        // The first ask makes the thread, which takes the count and holds
        // in the play until the gate opens.
        assert!(alert.ask());
        assert!(
            counted::until(LIMIT, || alert.owed.load(Ordering::Acquire) == 0),
            "the thread took the first ask"
        );
        let (wakes, _) = WAKES.get();
        assert!(alert.ask());
        assert_eq!(
            WAKES.get(),
            (wakes + 1, 1),
            "one wake, with the play already owed at it"
        );
        open.send(()).unwrap();
        open.send(()).unwrap();
        assert_eq!(alert.wait_played(2, LIMIT), 2, "both asks played");
    }

    /// Sends, on each play, whether its thread runs at user-initiated QoS.
    /// No sound.
    struct Classed(Sender<bool>);

    impl AlertSound for Classed {
        fn play(&self) {
            let _ = self
                .0
                .send(kui_frame::qos::current_thread_is_user_initiated());
        }
    }

    /// The alert's thread plays at user-initiated QoS, `kui_frame::qos`'s
    /// class for a worker that runs no frame: below the main thread's.
    #[test]
    fn the_alert_thread_plays_at_user_initiated_qos() {
        // The asker runs at the main thread's class, so a thread that kept
        // its maker's class would read user-interactive, not user-initiated.
        kui_frame::qos::set_current_thread_user_interactive().expect("the main thread's class");
        let (tx, classes) = mpsc::channel();
        let alert: &'static Alert<Classed> = Box::leak(Box::new(Alert::new(Classed(tx))));
        assert!(alert.ask());
        let mut class = None;
        counted::until(LIMIT, || {
            class = classes.try_recv().ok();
            class.is_some()
        });
        assert_eq!(class, Some(true), "the play ran at user-initiated QoS");
    }

    /// `system_beep`, the host's one production caller, asks the process's
    /// alert once, and the play is the user's alert sound,
    /// `kSystemSoundID_UserPreferredAlert` (0x1000 in `AudioServices.h`),
    /// with no completion block. The C call is the tests' recorder, so no
    /// sound plays; this is the one test that uses the process's alert.
    #[test]
    fn system_beep_asks_once_for_the_users_alert() {
        let alert = system();
        let played = alert.played.load(Ordering::Acquire);
        let (wakes, _) = WAKES.get();
        crate::app::host_calls::system_beep();
        assert_eq!(WAKES.get().0, wakes + 1, "one beep, one ask");
        assert!(
            alert.wait_played(played + 1, LIMIT) > played,
            "the ask was played"
        );
        let sounds = ALERT_SOUNDS.lock().unwrap().clone();
        assert!(
            !sounds.is_empty() && sounds.iter().all(|&sound| sound == (0x1000, true)),
            "the play is kSystemSoundID_UserPreferredAlert with no completion: {sounds:x?}"
        );
    }

    /// The main thread's cost of an ask, with a silent sound: a
    /// measurement, run by hand
    /// (`cargo test -p kui-host --lib alert::tests::ask_timing -- --ignored --nocapture`).
    /// No sound plays. The test's thread asks at user-interactive QoS, the
    /// main thread's class in an app (at the default class it may run on an
    /// efficiency core and read slower). A test build adds the wake's probe
    /// (one thread-local write) to each ask.
    #[test]
    #[ignore = "a measurement, run by hand with --ignored --nocapture"]
    fn ask_timing() {
        struct Silent;
        impl AlertSound for Silent {
            fn play(&self) {}
        }
        fn report(name: &str, mut micros: Vec<f64>) {
            let first = micros.remove(0);
            micros.sort_by(f64::total_cmp);
            let at = |q: f64| micros[((micros.len() - 1) as f64 * q) as usize];
            println!(
                "{name}: n={} first={first:.2} us; rest min={:.2} median={:.2} p90={:.2} p99={:.2} max={:.2} us",
                micros.len() + 1,
                at(0.0),
                at(0.5),
                at(0.9),
                at(0.99),
                at(1.0),
            );
        }
        kui_frame::qos::set_current_thread_user_interactive().expect("the main thread's class");
        for (name, count, gap) in [
            (
                "asks 5 ms apart (a parked thread each time)",
                1_000,
                Duration::from_millis(5),
            ),
            ("asks 200 us apart", 10_000, Duration::from_micros(200)),
        ] {
            let alert: &'static Alert<Silent> = Box::leak(Box::new(Alert::new(Silent)));
            let mut micros = Vec::with_capacity(count);
            for _ in 0..count {
                let start = Instant::now();
                alert.ask();
                micros.push(start.elapsed().as_secs_f64() * 1e6);
                thread::sleep(gap);
            }
            let asked = u32::try_from(count).unwrap();
            assert_eq!(alert.wait_played(asked, LIMIT), asked);
            report(name, micros);
        }
    }
}

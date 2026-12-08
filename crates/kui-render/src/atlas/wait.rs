//! A window's waits on the atlas: [`GlyphWaiter`], what a writer tells it
//! through, and [`WindowWait`], the atlas's record of it.
//!
//! Each window that draws glyphs joins the atlas once, at a wait index.
//! An entry's waiters are a bit set over those indices; windows past the
//! 63rd share the last bit ([`SHARED`]), and each of them is told of every
//! entry that bit waits on (more first-use waits end early for them; the
//! rest is the same).
//!
//! - **Outstanding.** A window counts the entries it waits on that are not
//!   done: one more when it first waits on an entry, one less when the
//!   entry is done. An entry a window stopped waiting on (its slot was
//!   reassigned or reset first) still counts until it is done, or until
//!   the worker reaches it in the first-use queue with no slot wanting it
//!   ([`AtlasState::forget`]).
//! - **Done.** A writer that makes an entry resident or unplaced tells its
//!   waiters, under the atlas lock: each one's landed flag is set; one
//!   inside its first-use wait is woken (and leaves it) once its count
//!   reaches 0; one registered for the rest is owed one waker call (and
//!   no longer registered), made after the writer's chunk, outside the
//!   lock ([`super::GlyphAtlas::chunk_done`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, OnceLock};

use super::AtlasState;

/// The wait index whose bit every window at it or past it shares.
pub(super) const SHARED: usize = 63;

/// The waiter bit of the window at wait index `index`.
pub(super) const fn bit(index: usize) -> u64 {
    1 << if index < SHARED { index } else { SHARED }
}

/// A window's side of its waits on the atlas.
pub(crate) struct GlyphWaiter {
    /// The window's first-use wait, paired with the atlas lock.
    pub(super) condvar: Condvar,
    /// An entry the window waits on is done since its last collect. Set
    /// under the atlas lock by a writer, cleared under it by the window.
    pub(super) landed: AtomicBool,
    /// What the window's thread is woken with when rasters it waits on
    /// land after its frame stopped waiting (kui-app's glue: a `WakeReason::PAINT` signal).
    waker: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl GlyphWaiter {
    pub(crate) fn new() -> Self {
        let condvar = Condvar::new();
        // std's condvar on macOS boxes its pthread condvar on first use: a
        // notify here makes that box now, at the window's creation, and
        // not in its first first-use wait, on a frame.
        condvar.notify_one();
        Self {
            condvar,
            landed: AtomicBool::new(false),
            waker: OnceLock::new(),
        }
    }

    /// Wake the window with `waker` from now on: false when it has one
    /// already (it keeps that one).
    pub(crate) fn set_waker(&self, waker: Box<dyn Fn() + Send + Sync>) -> bool {
        self.waker.set(waker).is_ok()
    }

    /// Whether an entry the window waits on is done since its last
    /// collect: one atomic load.
    pub(crate) fn landed(&self) -> bool {
        self.landed.load(Ordering::Acquire)
    }

    /// Call the window's waker, when it has one.
    pub(super) fn wake(&self) {
        if let Some(waker) = self.waker.get() {
            waker();
        }
    }
}

impl std::fmt::Debug for GlyphWaiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphWaiter")
            .field("landed", &self.landed())
            .field("waker", &self.waker.get().is_some())
            .finish_non_exhaustive()
    }
}

/// The atlas's record of one window's waits.
#[derive(Debug, Default)]
pub(super) struct WindowWait {
    /// `None`: the index is free.
    pub(super) waiter: Option<Arc<GlyphWaiter>>,
    /// Entries the window waits on that are not done (not kept at a
    /// shared index).
    pub(super) outstanding: u32,
    /// The window is inside its first-use wait.
    pub(super) waiting: bool,
    /// The window stopped waiting with entries outstanding: the next one
    /// done owes it a waker call.
    pub(super) registered: bool,
    /// It is owed a waker call.
    pub(super) owed: bool,
}

impl AtlasState {
    /// A window joins: its wait index, the lowest free one.
    pub(crate) fn join(&mut self, waiter: Arc<GlyphWaiter>) -> u32 {
        let joined = WindowWait {
            waiter: Some(waiter),
            ..WindowWait::default()
        };
        if let Some(index) = self.windows.iter().position(|w| w.waiter.is_none()) {
            self.windows[index] = joined;
            index as u32
        } else {
            self.windows.push(joined);
            (self.windows.len() - 1) as u32
        }
    }

    /// The window at `index` leaves: no entry waits for it from now on
    /// (a shared bit stays while another window holds it).
    pub(crate) fn leave(&mut self, index: u32) {
        let index = index as usize;
        let Some(slot) = self.windows.get_mut(index) else {
            return;
        };
        *slot = WindowWait::default();
        let shared_held = index >= SHARED
            && self.windows[SHARED..]
                .iter()
                .any(|window| window.waiter.is_some());
        if !shared_held {
            let clear = !bit(index);
            for entry in &mut self.entries {
                entry.waiters &= clear;
            }
        }
        while self.windows.last().is_some_and(|w| w.waiter.is_none()) {
            self.windows.pop();
        }
    }

    /// The window at `window` waits on entry `id`.
    pub(super) fn wait_on(&mut self, id: u32, window: u32) {
        let index = window as usize;
        let bit = bit(index);
        let entry = &mut self.entries[id as usize];
        if entry.waiters & bit == 0 {
            entry.waiters |= bit;
            if index < SHARED
                && let Some(slot) = self.windows.get_mut(index)
            {
                slot.outstanding += 1;
            }
        }
    }

    /// An entry `waiters` waited on is done: tell each of them.
    pub(super) fn settle(&mut self, waiters: u64) {
        let mut bits = waiters;
        while bits != 0 {
            let at = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let end = if at == SHARED {
                self.windows.len()
            } else {
                (at + 1).min(self.windows.len())
            };
            for index in at..end {
                let window = &mut self.windows[index];
                let Some(waiter) = &window.waiter else {
                    continue;
                };
                let shared = index >= SHARED;
                if !shared {
                    window.outstanding = window.outstanding.saturating_sub(1);
                }
                waiter.landed.store(true, Ordering::Release);
                if window.waiting && (shared || window.outstanding == 0) {
                    window.waiting = false;
                    waiter.condvar.notify_one();
                }
                if window.registered {
                    window.registered = false;
                    window.owed = true;
                }
            }
        }
    }

    /// The windows `waiters` stop waiting on an entry that is not done
    /// and that no slot wants any more: each one counts one entry less,
    /// and one inside its first-use wait is woken once its count reaches 0.
    /// Nothing landed, so no landed flag is set and no waker call is owed.
    /// Windows at the shared bit count nothing, and any landing wakes them.
    pub(super) fn forget(&mut self, waiters: u64) {
        let mut bits = waiters & !bit(SHARED);
        while bits != 0 {
            let at = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let Some(window) = self.windows.get_mut(at) else {
                continue;
            };
            let Some(waiter) = &window.waiter else {
                continue;
            };
            window.outstanding = window.outstanding.saturating_sub(1);
            if window.waiting && window.outstanding == 0 {
                window.waiting = false;
                waiter.condvar.notify_one();
            }
        }
    }

    /// Whether a raster worker serves the queues and is not stopping.
    pub(crate) const fn has_worker(&self) -> bool {
        self.worker.is_some() && !self.stop
    }

    /// How many windows are inside their first-use wait.
    #[cfg(feature = "testing")]
    pub(super) fn windows_waiting(&self) -> usize {
        self.windows.iter().filter(|window| window.waiting).count()
    }

    /// End every window's first-use wait: the worker is stopping or gone.
    pub(super) fn wake_waiting(&mut self) {
        for window in &mut self.windows {
            if window.waiting
                && let Some(waiter) = &window.waiter
            {
                window.waiting = false;
                waiter.condvar.notify_one();
            }
        }
    }

    /// The window at `window` is inside its first-use wait, or not.
    pub(crate) fn set_waiting(&mut self, window: u32, waiting: bool) {
        if let Some(slot) = self.windows.get_mut(window as usize) {
            slot.waiting = waiting;
        }
    }

    /// Whether the window at `window` is inside its first-use wait and not
    /// yet woken: a writer that wakes it clears this first, so a spurious
    /// wake waits on.
    pub(crate) fn is_waiting(&self, window: u32) -> bool {
        self.windows
            .get(window as usize)
            .is_some_and(|slot| slot.waiting)
    }

    /// The window at `window` waits on rasters past its frame (its next
    /// done entry owes it a waker call), or not; either way it is owed no
    /// call for what is done so far (its caller just collected that, or
    /// waits on nothing).
    pub(crate) fn set_registered(&mut self, window: u32, registered: bool) {
        if let Some(slot) = self.windows.get_mut(window as usize) {
            slot.registered = registered;
            slot.owed = false;
        }
    }

    /// Whether the window at `window` was owed a waker call and has not
    /// had it. For tests.
    #[cfg(test)]
    pub(crate) fn owed(&self, window: u32) -> bool {
        self.windows[window as usize].owed
    }

    /// The windows owed a waker call, into `out`; they are owed none from
    /// then on.
    pub(super) fn take_owed(&mut self, out: &mut Vec<Arc<GlyphWaiter>>) {
        for window in &mut self.windows {
            if std::mem::take(&mut window.owed)
                && let Some(waiter) = &window.waiter
            {
                out.push(Arc::clone(waiter));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use kui_records::GlyphKeyBits;

    use super::super::tests::state;
    use super::super::{GlyphRaster, Lookup};
    use super::*;

    fn key(n: u32) -> GlyphKeyBits {
        GlyphKeyBits::from_words([n, 0, 0, 0])
    }

    const RASTER: GlyphRaster<'static> = GlyphRaster {
        size: [0, 0],
        bearing: [0, 0],
        format: kui_records::SlotFormat::Coverage,
        pixels: &[],
    };

    #[test]
    fn a_done_entry_tells_each_window_that_waits_on_it_once() {
        let mut state = state(1024);
        let waiters: Vec<_> = (0..3).map(|_| Arc::new(GlyphWaiter::new())).collect();
        let index: Vec<u32> = waiters
            .iter()
            .map(|waiter| state.join(Arc::clone(waiter)))
            .collect();
        assert_eq!(index, [0, 1, 2]);
        // Windows 0 and 1 wait on key 1; window 0 twice (two slots).
        for window in [0, 0, 1] {
            assert!(matches!(
                state.request(key(1), window).0,
                Lookup::Pending { .. }
            ));
        }
        state.request(key(2), 0);
        assert_eq!(
            (state.windows[0].outstanding, state.windows[1].outstanding),
            (2, 1)
        );
        state.set_registered(1, true);
        state.begin(key(1), &RASTER, false).unwrap();
        assert!(waiters[0].landed() && waiters[1].landed() && !waiters[2].landed());
        assert_eq!(
            (state.windows[0].outstanding, state.windows[1].outstanding),
            (1, 0)
        );
        assert!(state.owed(1) && !state.owed(0), "only the registered one");
        assert!(!state.windows[1].registered, "a registration is one call");
        let mut out = Vec::new();
        state.take_owed(&mut out);
        assert_eq!(out.len(), 1);
        assert!(Arc::ptr_eq(&out[0], &waiters[1]));
        assert!(!state.owed(1));
    }

    #[test]
    fn windows_past_the_shared_index_share_its_bit() {
        let mut state = state(1024);
        let waiters: Vec<_> = (0..66).map(|_| Arc::new(GlyphWaiter::new())).collect();
        for waiter in &waiters {
            state.join(Arc::clone(waiter));
        }
        assert_eq!(bit(62), 1 << 62);
        assert_eq!(bit(63), bit(65));
        state.request(key(7), 64);
        state.begin(key(7), &RASTER, false).unwrap();
        assert!(waiters[63..].iter().all(|waiter| waiter.landed()));
        assert!(waiters[..63].iter().all(|waiter| !waiter.landed()));
        // A leaving window frees its index for the next to join, and no
        // entry waits for it.
        state.request(key(8), 5);
        state.leave(5);
        assert_eq!(state.join(Arc::new(GlyphWaiter::new())), 5);
        state.begin(key(8), &RASTER, false).unwrap();
        assert_eq!(state.windows[5].outstanding, 0);
        assert!(!waiters[5].landed());
    }
}

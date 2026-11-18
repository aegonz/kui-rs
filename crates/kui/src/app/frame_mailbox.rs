//! Single-slot, latest-wins handoff from the UI thread to the render thread.
//!
//! The UI thread produces a [`FrameSnapshot`] per frame and
//! [`publishes`](FrameMailbox::publish) it without ever blocking on the GPU.
//! The dedicated render thread parks in
//! [`wait_for_publication_within`](FrameMailbox::wait_for_publication_within)
//! until a snapshot is published, applies its surface riders, then takes the newest
//! snapshot with
//! [`take_latest_settled`](FrameMailbox::take_latest_settled), or with
//! [`take_latest`](FrameMailbox::take_latest) once its late-rider rounds
//! are spent. It acquires a drawable only for a snapshot whose composite
//! changes the screen, and takes again after the acquire, so a snapshot
//! published meanwhile replaces it (A9). The slot holds at most one snapshot:
//! publishing while one is already queued drops the older one (latest-wins),
//! so a fast producer never grows an unbounded backlog and the render thread
//! always presents the freshest frame. One-shot surface mutations riding a
//! displaced frame (resize / present mode / forced full damage) fold into
//! the surviving snapshot — they were `take()`n from the producer, so the
//! overwrite is their only chance to reach the render thread. The render
//! thread moves the reconfiguring riders (present mode, resize) off the
//! pending snapshot with
//! [`take_surface_riders`](FrameMailbox::take_surface_riders) before it
//! acquires, and with
//! [`take_latest_settled`](FrameMailbox::take_latest_settled) when one
//! arrives during the configure or the acquire, so a fold only ever carries
//! riders not yet applied. With `metrics`, the displaced frame's consumed
//! input is folded into the survivor's FrameTimings too, because the
//! survivor is the frame that shows that input.
//!
//! Shutdown is cooperative: [`shutdown`](FrameMailbox::shutdown) flips a flag
//! and wakes any parked consumer so its loop can exit.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use wgpu::PresentMode;

use crate::layout::Size;
use crate::render::{FrameSnapshot, PendingWindowGeometry};

/// Mutex-guarded mailbox state.
struct Inner {
    /// The pending frame, if one has been published since the last take.
    slot: Option<FrameSnapshot>,
    /// Set once shutdown is requested; unblocks a parked consumer.
    shutdown: bool,
    /// Whether the window may be presented to: `false` from creation until
    /// the system reports a new window visible (`release_first_present`),
    /// then `true` for good. A mailbox not created held starts `true`.
    shown: bool,
    /// The held frame went stale while the window waited (the window task
    /// gave up waiting, or the first report said occluded): its id, so the
    /// render thread presents a newer one instead. Set at most once, before
    /// `shown`.
    stale_frame_id: Option<u64>,
    /// The system reported the window visible, but the host kept the hold
    /// because a geometry change is still to be built: the window task
    /// releases it once that frame is published. The render thread then
    /// waits at most [`HELD_REPORT_BACKSTOP`] for it.
    reported: bool,
    /// Last published id for this mailbox's cumulative forward-span metric.
    #[cfg(feature = "metrics")]
    last_published_frame_id: Option<u64>,
    /// The frame `wait_for_publication` last reported, so that
    /// `take_latest` can tell whether a newer publication displaced it
    /// meanwhile.
    #[cfg(feature = "metrics")]
    awaited_frame_id: Option<u64>,
}

/// Maximum spent snapshot shells retained for buffer recycling (audit
/// C7). Three covers the steady-state in-flight population (one being
/// recorded, one queued, one being submitted for present); a burst beyond that
/// drops shells rather than hoarding their capacity.
const SHELL_POOL_CAP: usize = 3;

/// The riders that reconfigure the surface: a present-mode change and a
/// resize (V1-D12).
///
/// [`FrameMailbox::take_surface_riders`] moves them off the pending
/// publication, so the render thread applies them before it acquires a
/// drawable. `force_full_damage` is not one: it does not reconfigure, so it
/// stays on the snapshot unless a taken resize subsumes it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SurfaceRiders {
    /// The present mode to reconfigure to, if any.
    pub present_mode: Option<PresentMode>,
    /// The resize to apply, if any.
    pub pending_geometry: Option<PendingWindowGeometry>,
    /// The publication's viewport. A present-mode change forces full damage
    /// over it.
    pub viewport: Size,
}

impl SurfaceRiders {
    /// Whether a reconfiguring rider (a present mode or a resize) rides
    /// `snapshot`. Applying one configures the surface, which drops a held
    /// drawable.
    pub const fn ride(snapshot: &FrameSnapshot) -> bool {
        snapshot.present_mode.is_some() || snapshot.pending_geometry.is_some()
    }

    /// Move the reconfiguring riders off `snapshot`.
    ///
    /// `force_full_damage` stays unless a resize is taken: the resize forces
    /// full damage for its new viewport and subsumes it, as in V0.
    pub fn take_from(snapshot: &mut FrameSnapshot) -> Self {
        let pending_geometry = snapshot.pending_geometry.take();
        // A background change rides the forced damage, so that stays.
        if pending_geometry.is_some() && snapshot.background.is_none() {
            snapshot.force_full_damage = None;
        }
        Self {
            present_mode: snapshot.present_mode.take(),
            pending_geometry,
            viewport: snapshot.viewport,
        }
    }
}

/// Latest-wins, single-slot frame handoff shared as an `Arc` between the
/// UI thread (producer) and the render thread (consumer).
pub struct FrameMailbox {
    inner: Mutex<Inner>,
    /// Signalled on `publish` and `shutdown` to wake a parked consumer.
    available: Condvar,
    /// Bounded free-list of spent [`FrameSnapshot`] shells (audit C7).
    /// Fed by both return paths — the displaced shell on publish
    /// overwrite and the consumed shell after present — and drained by
    /// the producer before recording, so the three full primitive-stream
    /// `Vec`s circulate (swapped whole into the next snapshot, audit
    /// C-017) instead of re-allocated and freed cross-thread every
    /// frame. Separate lock from `inner`: recycling must never contend
    /// with the publish/wait hot path.
    shell_pool: Mutex<Vec<FrameSnapshot>>,
    /// Calls of [`Self::wait_until_shown`] (`testing`): the render thread
    /// makes one for a held mailbox and none for any other.
    #[cfg(any(test, feature = "testing"))]
    shown_waits: std::sync::atomic::AtomicU32,
}

/// How long the render thread waits after a visibility report the host
/// held back (a geometry change still to be built) before it presents
/// anyway: the backstop for a window task that publishes nothing. The
/// window task's first-frame flat retry, in the same units.
pub const HELD_REPORT_BACKSTOP: Duration = Duration::from_millis(250);

/// How a held first present ended ([`FrameMailbox::wait_until_shown`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldEnd {
    /// The window was reported visible: present the pending frame.
    Shown,
    /// The window was reported visible, and the pending frame is the one
    /// that went stale while it waited: apply its surface riders, then
    /// wait for a newer publication ([`FrameMailbox::wait_past_stale`]).
    Stale(u64),
    /// Shutdown came first: present nothing.
    Shutdown,
}

/// What [`FrameMailbox::wait_for_publication_within`] woke for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Publication {
    /// A frame is pending.
    Pending,
    /// The timeout passed with nothing pending.
    TimedOut,
    /// Shutdown was requested and nothing is pending.
    Shutdown,
}

impl FrameMailbox {
    /// Create an empty, live mailbox.
    pub fn new() -> Self {
        Self::with_first_present_held(false)
    }

    /// Create an empty, live mailbox whose window is not yet shown when
    /// `held`: the render thread presents nothing from it until
    /// [`Self::release_first_present`] (a new macOS window, which wgpu
    /// refuses a drawable until the system reports it visible).
    pub fn with_first_present_held(held: bool) -> Self {
        Self {
            inner: Mutex::new(Inner {
                slot: None,
                shutdown: false,
                shown: !held,
                stale_frame_id: None,
                reported: false,
                #[cfg(feature = "metrics")]
                last_published_frame_id: None,
                #[cfg(feature = "metrics")]
                awaited_frame_id: None,
            }),
            available: Condvar::new(),
            shell_pool: Mutex::new(Vec::new()),
            #[cfg(any(test, feature = "testing"))]
            shown_waits: std::sync::atomic::AtomicU32::new(0),
        }
    }

    /// Whether the window is shown: `false` only for a mailbox created held
    /// whose first present has not been released. The render thread reads
    /// it once, when it starts.
    pub fn is_shown(&self) -> bool {
        self.inner.lock().expect("frame mailbox poisoned").shown
    }

    /// Block until the window is shown or shutdown is requested, without
    /// taking a publication. The render thread calls it once, for its first
    /// frame, when the mailbox was created held: publications that land
    /// meanwhile replace one another in the slot (latest-wins) and fold
    /// their riders, so the frame it presents is the newest. Waits on the
    /// mailbox's condvar with no timeout: a window that is never shown costs
    /// the render thread one wake per publication and nothing else. After a
    /// report the host held back ([`Self::report_visible_held`]) it waits at
    /// most [`HELD_REPORT_BACKSTOP`], then releases the hold itself.
    pub fn wait_until_shown(&self) -> HoldEnd {
        #[cfg(any(test, feature = "testing"))]
        self.shown_waits
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        let mut backstop: Option<Instant> = None;
        while !inner.shown && !inner.shutdown {
            if inner.reported {
                let now = Instant::now();
                let by = *backstop.get_or_insert(now + HELD_REPORT_BACKSTOP);
                if now >= by {
                    inner.shown = true;
                    break;
                }
                inner = self
                    .available
                    .wait_timeout(inner, by - now)
                    .expect("frame mailbox poisoned")
                    .0;
            } else {
                inner = self.available.wait(inner).expect("frame mailbox poisoned");
            }
        }
        if !inner.shown {
            return HoldEnd::Shutdown;
        }
        match inner.stale_frame_id.take() {
            Some(stale) if inner.slot.as_ref().map(|frame| frame.frame_id) == Some(stale) => {
                HoldEnd::Stale(stale)
            }
            _ => HoldEnd::Shown,
        }
    }

    /// Block until a publication newer than the stale frame `stale` is
    /// pending, for at most [`HELD_REPORT_BACKSTOP`]: past it the stale
    /// frame is presented, so a window whose report never reached its task
    /// is not left blank. `false` on shutdown: present nothing more.
    pub fn wait_past_stale(&self, stale: u64) -> bool {
        let by = Instant::now() + HELD_REPORT_BACKSTOP;
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        while !inner.shutdown && inner.slot.as_ref().map(|frame| frame.frame_id) == Some(stale) {
            let now = Instant::now();
            if now >= by {
                break;
            }
            inner = self
                .available
                .wait_timeout(inner, by - now)
                .expect("frame mailbox poisoned")
                .0;
        }
        !inner.shutdown
    }

    /// The window task stopped waiting for the first visibility report
    /// (the flat retry ran out, or the first report said occluded): the
    /// pending frame, if any, is stale by the time the window is shown.
    /// Nothing once the window is shown.
    pub fn mark_held_frame_stale(&self) {
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        if !inner.shown {
            inner.stale_frame_id = inner.slot.as_ref().map(|frame| frame.frame_id);
        }
    }

    /// The system reported the window visible, but a geometry change is
    /// still to be built: the hold stays until the window task releases it
    /// after publishing that frame, or until [`HELD_REPORT_BACKSTOP`].
    pub fn report_visible_held(&self) {
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        if inner.shown || inner.reported {
            return;
        }
        inner.reported = true;
        drop(inner);
        self.available.notify_all();
    }

    /// The system reported the window visible: let the render thread
    /// present. Idempotent: only the first call has an effect.
    pub fn release_first_present(&self) {
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        if inner.shown {
            return;
        }
        inner.shown = true;
        drop(inner);
        self.available.notify_all();
    }

    /// Calls of [`Self::wait_until_shown`] so far (`testing`).
    #[cfg(any(test, feature = "testing"))]
    pub fn shown_waits(&self) -> u32 {
        self.shown_waits.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Publish a frame, dropping any older unconsumed one (latest-wins).
    /// Returns `Ok(Some(displaced))` with the displaced frame's rider-clean
    /// shell for buffer recycling (audit C7), `Ok(None)` when the slot was
    /// empty, or `Err(snapshot)` when shutdown is already latched.
    ///
    /// Never blocks the producer: it takes the lock only long enough to
    /// overwrite the slot, then signals one waiter. Called on the UI
    /// thread's critical path, so it must stay cheap.
    pub fn publish(
        &self,
        mut snapshot: FrameSnapshot,
        metrics: &crate::metrics::MetricsCollector,
    ) -> Result<Option<FrameSnapshot>, FrameSnapshot> {
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        if inner.shutdown {
            return Err(snapshot);
        }
        // Latest-wins backpressure: if a frame was already queued, the UI
        // thread outran the render thread and that frame's *content* is
        // discarded. Its one-shot surface mutations must not be: they were
        // take()n from the producer and exist nowhere else, and the render
        // thread applies them only from snapshots it dequeues. Fold them
        // into the survivor (the new frame's own value wins when both are
        // set — it is the later decision).
        let displaced = inner.slot.take().map(|mut displaced| {
            snapshot.pending_geometry = snapshot.pending_geometry.or(displaced.pending_geometry);
            snapshot.present_mode = snapshot.present_mode.or(displaced.present_mode);
            snapshot.force_full_damage = snapshot.force_full_damage.or(displaced.force_full_damage);
            snapshot.background = snapshot.background.or(displaced.background);
            // The riders now live on the survivor; the shell goes back
            // rider-CLEAN so a recycled shell can never re-apply a
            // consumed one-shot mutation.
            displaced.pending_geometry = None;
            displaced.present_mode = None;
            displaced.force_full_damage = None;
            displaced.background = None;
            #[cfg(feature = "metrics")]
            {
                displaced.published_at = None;
                // The displaced frame's input reaches the screen with the
                // survivor, so the survivor's input latency must include it.
                // Copied, not moved: the displaced record keeps its own.
                fold_displaced_input(&mut snapshot.timings, &displaced.timings);
            }
            displaced
        });
        #[cfg(feature = "metrics")]
        {
            let frame_id_advance = inner
                .last_published_frame_id
                .map_or(1, |previous| snapshot.frame_id.wrapping_sub(previous));
            inner.last_published_frame_id = Some(snapshot.frame_id);
            // Publish accounting must precede slot visibility. Otherwise the
            // render thread could terminalize this snapshot before its
            // publication counter, producing a transient impossible epoch.
            metrics.record_frame_publication(frame_id_advance, displaced.is_some());
        }
        #[cfg(not(feature = "metrics"))]
        let _ = metrics;
        inner.slot = Some(snapshot);
        drop(inner);
        self.available.notify_one();
        Ok(displaced)
    }

    /// Return a spent snapshot shell to the bounded recycling pool
    /// (audit C7). Shells must arrive transport-clean: the displaced path
    /// clears folded riders and its obsolete publish timestamp in
    /// [`Self::publish`]; the consumed path cleans after its submission attempt.
    /// With `metrics`, a shell must also carry default frame timings. They
    /// are not a rider, so a displaced frame keeps its own (its consumed
    /// input is copied onto the survivor, not moved); its terminal owner
    /// commits and resets them before recycling the shell.
    pub fn recycle_shell(&self, shell: FrameSnapshot) {
        debug_assert!(
            shell.pending_geometry.is_none()
                && shell.present_mode.is_none()
                && shell.force_full_damage.is_none()
                && shell.background.is_none(),
            "recycled snapshot shells must be rider-clean — a retained \
             one-shot mutation would leak into the shell's next frame"
        );
        #[cfg(feature = "metrics")]
        debug_assert!(
            shell.published_at.is_none(),
            "a recycled snapshot shell must not retain a publish timestamp"
        );
        #[cfg(feature = "metrics")]
        debug_assert!(
            shell.timings == kui_frame::timings::FrameTimings::default(),
            "a recycled snapshot shell must not retain frame timings — commit them first"
        );
        let mut pool = self.shell_pool.lock().expect("shell pool poisoned");
        if pool.len() < SHELL_POOL_CAP {
            pool.push(shell);
        }
        // Else: drop the shell here. The pool is at capacity, so the
        // steady-state population is already covered; holding more only
        // hoards peak-frame buffer capacity.
    }

    /// Take a recycled shell for the next recording, if one is pooled.
    pub fn take_shell(&self) -> Option<FrameSnapshot> {
        self.shell_pool.lock().expect("shell pool poisoned").pop()
    }

    /// Block until a publication is pending or shutdown is requested,
    /// without taking it (V1-D12), or until `timeout` passes when one is
    /// given.
    ///
    /// [`Publication::Pending`] when a frame is pending. The render thread
    /// then applies its surface riders ([`Self::take_surface_riders`]),
    /// takes the newest publication and checks its composite, and acquires a
    /// drawable only if the composite changes the screen (A9). After the
    /// acquire it takes again. Each take uses [`Self::take_latest_settled`],
    /// which hands back a rider published meanwhile instead, and
    /// [`Self::take_latest`] once the late-rider rounds are spent. A frame
    /// published while the acquire blocked is therefore the one presented.
    /// [`Publication::Shutdown`] once shutdown is requested and the slot is
    /// empty; a frame published before shutdown is still reported first.
    /// [`Publication::TimedOut`] when the timeout passed with neither. A
    /// pending frame, then shutdown, is checked first, so a timeout never
    /// hides either. `None` waits as long as it takes; only a timed wait
    /// reads the clock, once. The consumer parks here with zero CPU between
    /// frames.
    pub fn wait_for_publication_within(&self, timeout: Option<Duration>) -> Publication {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        loop {
            if let Some(frame_id) = inner.slot.as_ref().map(|pending| pending.frame_id) {
                #[cfg(feature = "metrics")]
                {
                    inner.awaited_frame_id = Some(frame_id);
                }
                #[cfg(not(feature = "metrics"))]
                let _ = frame_id;
                return Publication::Pending;
            }
            if inner.shutdown {
                return Publication::Shutdown;
            }
            inner = match deadline {
                None => self.available.wait(inner).expect("frame mailbox poisoned"),
                Some(deadline) => {
                    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                        return Publication::TimedOut;
                    };
                    self.available
                        .wait_timeout(inner, left)
                        .expect("frame mailbox poisoned")
                        .0
                }
            };
        }
    }

    /// [`Self::wait_for_publication_within`] with no timeout: `true` when a
    /// frame is pending, `false` on shutdown.
    #[cfg(test)]
    pub fn wait_for_publication(&self) -> bool {
        self.wait_for_publication_within(None) == Publication::Pending
    }

    /// Take the newest publication without blocking, or `None` if the slot
    /// is empty. Ignores shutdown.
    ///
    /// With `metrics`, the first take after [`Self::wait_for_publication_within`]
    /// sets `FrameTimings::swapped_after_acquire` when the frame taken is
    /// not the one it reported: a newer publication displaced it while the
    /// render thread configured the surface. A later take marks nothing; the
    /// render thread marks a frame that replaces a checked one itself (A9).
    pub fn take_latest(&self) -> Option<FrameSnapshot> {
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        Self::take_locked(&mut inner)
    }

    /// Take the newest publication once no reconfiguring rider rides it
    /// (V1-D12).
    ///
    /// `Ok(Some(snapshot))` is the newest publication, and it carries no
    /// present-mode or resize rider, so it renders into the surface
    /// configuration the held drawable came from: that is the loop's
    /// surface-generation check. `Err(riders)`: the newest publication
    /// carries riders published during the last configure or acquire. They
    /// are moved off it, as [`Self::take_surface_riders`] does, and it stays
    /// pending: apply them, acquire again, and call this again. `Ok(None)`:
    /// nothing is pending. A take marks `swapped_after_acquire` as
    /// [`Self::take_latest`] does, against the frame
    /// [`Self::wait_for_publication_within`] reported.
    pub fn take_latest_settled(&self) -> Result<Option<FrameSnapshot>, SurfaceRiders> {
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        if let Some(pending) = inner.slot.as_mut()
            && SurfaceRiders::ride(pending)
        {
            return Err(SurfaceRiders::take_from(pending));
        }
        Ok(Self::take_locked(&mut inner))
    }

    /// Take the slot under the caller's lock, marking the swap (`metrics`).
    fn take_locked(inner: &mut Inner) -> Option<FrameSnapshot> {
        #[cfg(feature = "metrics")]
        let awaited = inner.awaited_frame_id.take();
        #[cfg_attr(not(feature = "metrics"), allow(unused_mut))]
        let mut taken = inner.slot.take();
        #[cfg(feature = "metrics")]
        if let (Some(snapshot), Some(awaited)) = (taken.as_mut(), awaited) {
            snapshot.timings.swapped_after_acquire = snapshot.frame_id != awaited;
        }
        taken
    }

    /// Move the pending publication's surface riders off it (V1-D12).
    ///
    /// The render thread applies them (present mode, resize) before it
    /// acquires. Empty riders when nothing is pending.
    ///
    /// Moved, not copied: the composite never applies a taken rider again,
    /// which would configure twice and drop the new drawable, and a
    /// publication that displaces this one folds nothing already applied.
    /// A rider published after this call rides the newer snapshot.
    pub fn take_surface_riders(&self) -> SurfaceRiders {
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        inner
            .slot
            .as_mut()
            .map_or_else(SurfaceRiders::default, SurfaceRiders::take_from)
    }

    /// Request shutdown and wake any parked consumer so it observes the
    /// flag and exits. Idempotent.
    pub fn shutdown(&self) {
        let mut inner = self.inner.lock().expect("frame mailbox poisoned");
        inner.shutdown = true;
        drop(inner);
        self.available.notify_all();
    }
}

impl Default for FrameMailbox {
    fn default() -> Self {
        Self::new()
    }
}

/// Fold a displaced frame's consumed input into the frame that displaced it
/// (`metrics`).
///
/// The input frame N consumed is first shown by N+1, the frame that
/// displaced it, so N+1's input latency must start at N's input. The
/// survivor's oldest becomes the earliest non-zero oldest, with that
/// input's receipt, and the counts add, saturating. The newest and what
/// rides with it (receipt, dequeue, OS-time cause) stay the survivor's own
/// unless it consumed no input, in which case it takes the displaced
/// frame's and is marked as carrying it (`input_newest_carried`). The
/// survivor counts the displaced frame, and every frame that one had
/// folded, in `input_folded_frames`.
///
/// The displaced record's input fields are left unchanged. It is committed as
/// `Overwritten`, and `WindowTimings::commit_frame` feeds only `Submitted`
/// records to the input-latency histograms, so no input is counted twice
/// there. `publish` runs it under the mailbox lock it already holds, and the
/// render thread when a newer publication replaces a frame it checked (A9).
/// It never allocates.
#[cfg(feature = "metrics")]
pub(super) fn fold_displaced_input(
    survivor: &mut kui_frame::timings::FrameTimings,
    displaced: &kui_frame::timings::FrameTimings,
) {
    if displaced.input_count == 0 {
        return;
    }
    if survivor.input_count == 0 {
        survivor.input_newest_ns = displaced.input_newest_ns;
        survivor.input_newest_received_ns = displaced.input_newest_received_ns;
        survivor.input_newest_dequeued_ns = displaced.input_newest_dequeued_ns;
        survivor.input_newest_os = displaced.input_newest_os;
        survivor.input_newest_os_ns = displaced.input_newest_os_ns;
        survivor.input_newest_carried = true;
    }
    let theirs_older = survivor.input_oldest_ns == 0
        || (displaced.input_oldest_ns != 0 && displaced.input_oldest_ns < survivor.input_oldest_ns);
    if theirs_older {
        survivor.input_oldest_ns = displaced.input_oldest_ns;
        survivor.input_oldest_received_ns = displaced.input_oldest_received_ns;
    }
    survivor.input_count = survivor.input_count.saturating_add(displaced.input_count);
    survivor.input_folded_frames = survivor
        .input_folded_frames
        .saturating_add(displaced.input_folded_frames)
        .saturating_add(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;
    #[cfg(feature = "metrics")]
    use std::time::Instant;

    use wgpu::PresentMode;

    use crate::damage::FullDamageReason;
    use crate::event::WindowGeometry;
    use crate::render::PendingWindowGeometry;

    /// Build a minimal snapshot tagged with `frame_id` so tests can assert
    /// *which* frame the consumer received (drop-old correctness).
    fn snapshot(frame_id: u64) -> FrameSnapshot {
        let mut snapshot = FrameSnapshot::from_recording(vec![], vec![], vec![], None);
        snapshot.frame_id = frame_id;
        snapshot
    }

    fn publish(mailbox: &FrameMailbox, snapshot: FrameSnapshot) -> Option<FrameSnapshot> {
        mailbox
            .publish(snapshot, crate::metrics::metrics())
            .expect("test mailbox is live")
    }

    /// Build a resize rider for the one-shot-mutation fold tests.
    fn test_geometry(width: u32, height: u32) -> PendingWindowGeometry {
        PendingWindowGeometry::new(
            WindowGeometry::from_logical_pixels(width, height, 1.0),
            FullDamageReason::Resize,
        )
    }

    #[test]
    fn publish_then_take_latest_returns_it_once() {
        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot(7));

        let first = mailbox.take_latest();
        assert_eq!(first.map(|s| s.frame_id), Some(7));
        assert!(
            mailbox.take_latest().is_none(),
            "slot must be empty after the first take",
        );
    }

    #[test]
    fn two_publishes_before_take_keep_only_the_latest() {
        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot(1));
        publish(&mailbox, snapshot(2));

        let taken = mailbox.take_latest();
        assert_eq!(
            taken.map(|s| s.frame_id),
            Some(2),
            "latest-wins: the older frame must have been dropped",
        );
        assert!(mailbox.take_latest().is_none());
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn overwrite_keeps_only_the_surviving_frames_publish_timestamp() {
        let mailbox = FrameMailbox::new();
        let base = Instant::now();
        let mut older = snapshot(1);
        older.published_at = Some(base);
        let mut newer = snapshot(2);
        newer.published_at = Some(base + Duration::from_millis(8));

        publish(&mailbox, older);
        let displaced = publish(&mailbox, newer).expect("older frame displaced");

        assert!(
            displaced.published_at.is_none(),
            "an overwritten shell must be timestamp-clean before recycling"
        );
        let survivor = mailbox.take_latest().expect("newest frame survives");
        assert_eq!(
            survivor.published_at,
            Some(base + Duration::from_millis(8)),
            "latest-wins must never fold an overwritten frame's timestamp"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn publication_metrics_count_frame_id_span_and_overwrite_before_delivery() {
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        mailbox
            .publish(snapshot(7), &collector)
            .expect("mailbox is live");
        mailbox
            .publish(snapshot(10), &collector)
            .expect("mailbox is live");

        let metrics = collector.collect_present_submission_metrics();
        assert_eq!(metrics.published_frame_count, 2);
        assert_eq!(metrics.published_frame_id_span, 4);
        assert_eq!(metrics.mailbox_overwrite_count, 1);
        assert_eq!(metrics.inflight_frame_count, 1);
        assert_eq!(metrics.present_submission_count, 0);
    }

    // One-shot surface mutations (resize / present mode / forced full
    // damage) are take()n from the producer and ride exactly one snapshot.
    // A latest-wins overwrite must fold them into the surviving frame —
    // dropping them with the displaced frame would lose e.g. the final
    // Resized of a drag, leaving the GPU surface permanently stale.

    #[test]
    fn publish_overwrite_preserves_displaced_one_shot_mutations() {
        let mailbox = FrameMailbox::new();
        let mut with_geometry = snapshot(1);
        with_geometry.pending_geometry = Some(test_geometry(800, 600));
        publish(&mailbox, with_geometry);
        publish(&mailbox, snapshot(2)); // overwrite before the consumer wakes

        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(taken.frame_id, 2, "latest-wins must keep the new frame");
        assert!(
            taken.pending_geometry.is_some(),
            "displaced geometry must fold into the survivor",
        );
    }

    #[test]
    fn publish_overwrite_keeps_newest_geometry_when_both_carry_one() {
        let mailbox = FrameMailbox::new();
        let mut older = snapshot(1);
        older.pending_geometry = Some(test_geometry(800, 600));
        let mut newer = snapshot(2);
        newer.pending_geometry = Some(test_geometry(900, 700));
        publish(&mailbox, older);
        publish(&mailbox, newer);

        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(
            taken.pending_geometry,
            Some(test_geometry(900, 700)),
            "the surviving frame's own geometry must win the fold",
        );
    }

    #[test]
    fn publish_overwrite_preserves_displaced_present_mode() {
        let mailbox = FrameMailbox::new();
        let mut with_mode = snapshot(1);
        with_mode.present_mode = Some(PresentMode::Immediate);
        publish(&mailbox, with_mode);
        publish(&mailbox, snapshot(2));

        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(
            taken.present_mode,
            Some(PresentMode::Immediate),
            "displaced present mode must fold into the survivor",
        );
    }

    #[test]
    fn publish_overwrite_keeps_newest_present_mode_when_both_carry_one() {
        let mailbox = FrameMailbox::new();
        let mut older = snapshot(1);
        older.present_mode = Some(PresentMode::Immediate);
        let mut newer = snapshot(2);
        newer.present_mode = Some(PresentMode::Fifo);
        publish(&mailbox, older);
        publish(&mailbox, newer);

        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(
            taken.present_mode,
            Some(PresentMode::Fifo),
            "the surviving frame's own present mode must win the fold",
        );
    }

    #[test]
    fn publish_overwrite_preserves_displaced_force_full_damage() {
        let mailbox = FrameMailbox::new();
        let mut with_damage = snapshot(1);
        with_damage.force_full_damage = Some(FullDamageReason::InitialFrame);
        publish(&mailbox, with_damage);
        publish(&mailbox, snapshot(2));

        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(
            taken.force_full_damage,
            Some(FullDamageReason::InitialFrame),
            "displaced forced full damage must fold into the survivor",
        );
    }

    #[test]
    fn a_held_first_present_waits_until_released_and_only_then() {
        let mailbox = Arc::new(FrameMailbox::with_first_present_held(true));
        assert!(!mailbox.is_shown());
        let waiter = {
            let mailbox = Arc::clone(&mailbox);
            std::thread::spawn(move || mailbox.wait_until_shown())
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!waiter.is_finished(), "nothing released it yet");
        mailbox.release_first_present();
        waiter.join().expect("the wait returns on release");
        assert!(mailbox.is_shown());
        mailbox.wait_until_shown();
        assert_eq!(mailbox.shown_waits(), 2);
        assert!(FrameMailbox::new().is_shown(), "not held by default");
    }

    #[test]
    fn publish_overwrite_folds_a_displaced_background_change_newest_first() {
        use crate::style::Color;
        let mailbox = FrameMailbox::new();
        let mut older = snapshot(1);
        older.background = Some(Color::rgb(1, 1, 1));
        older.force_full_damage = Some(FullDamageReason::Background);
        publish(&mailbox, older);
        publish(&mailbox, snapshot(2));
        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(taken.background, Some(Color::rgb(1, 1, 1)));
        assert_eq!(taken.force_full_damage, Some(FullDamageReason::Background));
        drop(taken);

        let mut older = snapshot(3);
        older.background = Some(Color::rgb(1, 1, 1));
        older.force_full_damage = Some(FullDamageReason::Background);
        let mut newer = snapshot(4);
        newer.background = Some(Color::rgb(2, 2, 2));
        newer.force_full_damage = Some(FullDamageReason::Background);
        publish(&mailbox, older);
        publish(&mailbox, newer);
        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(
            taken.background,
            Some(Color::rgb(2, 2, 2)),
            "the newest background wins the fold"
        );
    }

    #[test]
    fn publish_overwrite_keeps_newest_force_full_damage_when_both_carry_one() {
        let mailbox = FrameMailbox::new();
        let mut older = snapshot(1);
        older.force_full_damage = Some(FullDamageReason::InitialFrame);
        let mut newer = snapshot(2);
        newer.force_full_damage = Some(FullDamageReason::Surface);
        publish(&mailbox, older);
        publish(&mailbox, newer);

        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(
            taken.force_full_damage,
            Some(FullDamageReason::Surface),
            "the surviving frame's own damage cause must win the fold",
        );
    }

    #[test]
    fn publish_overwrite_chains_folds_across_successive_displacements() {
        // Fold composition must be transitive: A's rider folds into B when
        // B displaces A, and the *folded* B (not bare B) folds into C when
        // C displaces B. The survivor must carry riders from every
        // displaced frame in the chain, not just the immediately previous
        // one.
        let mailbox = FrameMailbox::new();
        let mut with_geometry = snapshot(1);
        with_geometry.pending_geometry = Some(test_geometry(800, 600));
        let mut with_mode = snapshot(2);
        with_mode.present_mode = Some(PresentMode::Immediate);
        publish(&mailbox, with_geometry);
        publish(&mailbox, with_mode);
        publish(&mailbox, snapshot(3)); // bare frame displaces the folded one

        let taken = mailbox.take_latest().expect("latest frame");
        assert_eq!(taken.frame_id, 3, "latest-wins must keep the newest frame");
        assert_eq!(
            taken.pending_geometry,
            Some(test_geometry(800, 600)),
            "geometry displaced two publishes ago must still reach the survivor",
        );
        assert_eq!(
            taken.present_mode,
            Some(PresentMode::Immediate),
            "present mode displaced one publish ago must also reach the survivor",
        );
    }

    // ── Snapshot-shell recycling (audit C7) ─────────────────────────────

    /// `publish` hands the displaced snapshot back so the producer can
    /// recycle its buffers instead of re-allocating three full primitive-
    /// stream `Vec`s per frame. The displaced shell's riders were folded
    /// INTO the survivor — the returned shell must come back rider-clean
    /// so a recycled shell can never re-apply a consumed mutation.
    #[test]
    fn publish_returns_the_displaced_snapshot_rider_clean() {
        let mailbox = FrameMailbox::new();
        assert!(
            publish(&mailbox, snapshot(1)).is_none(),
            "publishing into an empty slot displaces nothing"
        );

        let mut displaced_to_be = snapshot(2);
        displaced_to_be.pending_geometry = Some(test_geometry(800, 600));
        displaced_to_be.present_mode = Some(PresentMode::Immediate);
        displaced_to_be.force_full_damage = Some(FullDamageReason::InitialFrame);
        // Frame 2 displaces frame 1; frame 1 carried no riders.
        let first_displaced = publish(&mailbox, displaced_to_be).expect("displaces frame 1");
        assert_eq!(first_displaced.frame_id, 1);

        // Frame 3 displaces frame 2, whose riders fold into frame 3.
        let shell = publish(&mailbox, snapshot(3)).expect("displaces frame 2");
        assert_eq!(shell.frame_id, 2);
        assert!(
            shell.pending_geometry.is_none()
                && shell.present_mode.is_none()
                && shell.force_full_damage.is_none(),
            "the returned shell must be rider-clean — its riders were \
             folded into the survivor"
        );
        let survivor = mailbox.take_latest().expect("latest frame");
        assert_eq!(survivor.frame_id, 3);
        assert!(survivor.pending_geometry.is_some(), "fold still works");
    }

    /// The shell pool is a bounded free-list: both return paths (the
    /// displaced shell on the producer side, the consumed shell on the
    /// render thread side) feed it; the producer drains it before
    /// recording. Capped so a burst can never hoard memory.
    #[test]
    fn shell_pool_round_trips_and_caps() {
        let mailbox = FrameMailbox::new();
        assert!(mailbox.take_shell().is_none(), "fresh pool is empty");

        for id in 0..5 {
            mailbox.recycle_shell(snapshot(id));
        }
        let mut drained = 0;
        while mailbox.take_shell().is_some() {
            drained += 1;
        }
        assert_eq!(
            drained, 3,
            "the pool must cap at 3 shells; extra recycles drop"
        );
        assert!(mailbox.take_shell().is_none());
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn publish_after_shutdown_is_rejected_without_entering_delivery_population() {
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        mailbox.shutdown();

        let published_at = Instant::now();
        let mut frame = snapshot(17);
        frame.pending_geometry = Some(test_geometry(800, 600));
        frame.present_mode = Some(PresentMode::Immediate);
        frame.force_full_damage = Some(FullDamageReason::Surface);
        frame.published_at = Some(published_at);

        let rejected = mailbox
            .publish(frame, &collector)
            .expect_err("a shut-down mailbox must return the unpublished snapshot");

        assert_eq!(rejected.frame_id, 17);
        assert_eq!(rejected.pending_geometry, Some(test_geometry(800, 600)));
        assert_eq!(rejected.present_mode, Some(PresentMode::Immediate));
        assert_eq!(rejected.force_full_damage, Some(FullDamageReason::Surface));
        assert_eq!(rejected.published_at, Some(published_at));
        assert!(!mailbox.wait_for_publication());
        let metrics = collector.collect_present_submission_metrics();
        assert_eq!(metrics.published_frame_count, 0);
        assert_eq!(metrics.published_frame_id_span, 0);
        assert_eq!(metrics.mailbox_overwrite_count, 0);
        assert_eq!(metrics.present_submission_count, 0);
        assert_eq!(metrics.present_submission_failure_count, 0);
        assert_eq!(metrics.inflight_frame_count, 0);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn displaced_shell_keeps_frame_timings_for_the_producer_to_commit() {
        use kui_frame::timings::{FrameStage, FrameTimings};

        let mailbox = FrameMailbox::new();
        let mut older = snapshot(1);
        older.timings = FrameTimings::new(1);
        older
            .timings
            .set_stamp(FrameStage::ProduceStart, Instant::now());
        publish(&mailbox, older);
        let displaced = publish(&mailbox, snapshot(2)).expect("older frame displaced");
        assert_eq!(displaced.timings.frame_id, 1);
        assert!(
            displaced.timings.stamp(FrameStage::ProduceStart).is_some(),
            "timings are not a rider: they stay with their own frame so RenderThread::publish can commit it as Overwritten"
        );
        assert_eq!(
            mailbox
                .take_latest()
                .map(|survivor| survivor.timings.frame_id),
            Some(0),
            "the survivor keeps its own (unstamped) timings"
        );
    }

    /// A snapshot whose timings record the inputs `(received_us,
    /// dequeued_us)`, in microseconds after the timing epoch.
    #[cfg(feature = "metrics")]
    fn snapshot_with_input(frame_id: u64, inputs: &[(u64, u64)]) -> FrameSnapshot {
        use crate::metrics::InputSpan;
        use kui_frame::timings::{FrameTimings, timing_epoch};

        let mut frame = snapshot(frame_id);
        frame.timings = FrameTimings::new(frame_id);
        let mut span = InputSpan::default();
        for &(received_us, dequeued_us) in inputs {
            span.note(
                timing_epoch() + Duration::from_micros(received_us),
                timing_epoch() + Duration::from_micros(dequeued_us),
            );
        }
        span.apply_to(&mut frame.timings);
        frame
    }

    #[cfg(feature = "metrics")]
    fn stamp_us(micros: u64) -> u64 {
        kui_frame::timings::stamp_ns(
            kui_frame::timings::timing_epoch() + Duration::from_micros(micros),
        )
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn overwrite_folds_the_displaced_frames_input_into_the_survivor() {
        // N consumed input, then N+1 (no input) displaced it before the
        // render thread took it: N+1 is the frame that delivers N's input to
        // the screen, so it must carry that input.
        let mailbox = FrameMailbox::new();
        publish(
            &mailbox,
            snapshot_with_input(1, &[(1_000, 1_100), (2_000, 2_100)]),
        );
        let displaced = publish(&mailbox, snapshot_with_input(2, &[])).expect("frame 1 displaced");
        let survivor = mailbox.take_latest().expect("frame 2 survives").timings;
        assert_eq!(survivor.frame_id, 2);
        assert_eq!(survivor.input_count, 2);
        assert_eq!(survivor.input_oldest_ns, stamp_us(1_000));
        assert_eq!(
            survivor.input_newest_ns,
            stamp_us(2_000),
            "a survivor without input of its own takes the displaced newest"
        );
        assert_eq!(survivor.input_newest_dequeued_ns, stamp_us(2_100));
        assert_eq!(
            survivor.input_newest_received_ns,
            stamp_us(2_000),
            "the displaced newest's receipt comes with it"
        );
        assert_eq!(
            (
                displaced.timings.input_count,
                displaced.timings.input_oldest_ns,
                displaced.timings.input_newest_ns,
                displaced.timings.input_newest_dequeued_ns,
            ),
            (2, stamp_us(1_000), stamp_us(2_000), stamp_us(2_100)),
            "the displaced frame keeps its own input for its Overwritten record"
        );

        // N+1 consumed newer input of its own: it keeps its newest, takes
        // N's older oldest, and counts both frames' input.
        let mailbox = FrameMailbox::new();
        publish(
            &mailbox,
            snapshot_with_input(3, &[(1_000, 1_100), (2_000, 2_100)]),
        );
        publish(&mailbox, snapshot_with_input(4, &[(5_000, 5_300)]));
        let survivor = mailbox.take_latest().expect("frame 4 survives").timings;
        assert_eq!(survivor.input_count, 3);
        assert_eq!(survivor.input_oldest_ns, stamp_us(1_000));
        assert_eq!(survivor.input_newest_ns, stamp_us(5_000));
        assert_eq!(survivor.input_newest_dequeued_ns, stamp_us(5_300));
    }

    /// A report must tell a survivor answering its own input from one that
    /// only carries a displaced frame's, and count the frames folded.
    #[test]
    #[cfg(feature = "metrics")]
    fn a_fold_marks_carried_input_counts_the_folded_frames_and_keeps_the_oldest_receipt() {
        let mailbox = FrameMailbox::new();
        let mut first = snapshot_with_input(1, &[(1_000, 1_100), (2_000, 2_100)]);
        first.timings.input_oldest_received_ns = stamp_us(1_050);
        publish(&mailbox, first);
        publish(&mailbox, snapshot_with_input(2, &[]));
        publish(&mailbox, snapshot_with_input(3, &[]));
        let carried = mailbox.take_latest().expect("frame 3 survives").timings;
        assert!(carried.input_newest_carried, "no input of its own");
        assert_eq!(carried.input_folded_frames, 2, "frames 1 and 2");
        assert_eq!(carried.input_oldest_received_ns, stamp_us(1_050));

        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot_with_input(4, &[(1_000, 1_100)]));
        publish(&mailbox, snapshot_with_input(5, &[(5_000, 5_300)]));
        let own = mailbox.take_latest().expect("frame 5 survives").timings;
        assert!(!own.input_newest_carried, "its newest is its own");
        assert_eq!(own.input_folded_frames, 1);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn input_folds_chain_across_successive_displacements_and_saturate() {
        // A's input folds into B, and the folded B folds into C.
        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot_with_input(1, &[(1_000, 1_100)]));
        publish(&mailbox, snapshot_with_input(2, &[]));
        publish(&mailbox, snapshot_with_input(3, &[]));
        let survivor = mailbox.take_latest().expect("frame 3 survives").timings;
        assert_eq!(survivor.input_count, 1);
        assert_eq!(survivor.input_oldest_ns, stamp_us(1_000));
        assert_eq!(survivor.input_newest_ns, stamp_us(1_000));
        assert_eq!(survivor.input_newest_dequeued_ns, stamp_us(1_100));

        // A displaced frame without input leaves the survivor's input alone.
        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot_with_input(4, &[]));
        publish(&mailbox, snapshot_with_input(5, &[(3_000, 3_200)]));
        let survivor = mailbox.take_latest().expect("frame 5 survives").timings;
        assert_eq!(
            (
                survivor.input_count,
                survivor.input_oldest_ns,
                survivor.input_newest_ns,
                survivor.input_newest_dequeued_ns,
            ),
            (1, stamp_us(3_000), stamp_us(3_000), stamp_us(3_200))
        );

        // The summed count saturates instead of wrapping.
        let mailbox = FrameMailbox::new();
        let mut older = snapshot_with_input(6, &[(1_000, 1_100)]);
        older.timings.input_count = u32::MAX - 1;
        publish(&mailbox, older);
        publish(
            &mailbox,
            snapshot_with_input(7, &[(2_000, 2_100), (3_000, 3_100)]),
        );
        let survivor = mailbox.take_latest().expect("frame 7 survives").timings;
        assert_eq!(survivor.input_count, u32::MAX);
    }

    #[test]
    #[cfg(all(feature = "metrics", debug_assertions))]
    #[should_panic(expected = "must not retain frame timings")]
    fn recycling_a_shell_with_uncommitted_timings_panics_in_debug() {
        let mailbox = FrameMailbox::new();
        let mut shell = snapshot(1);
        shell.timings = kui_frame::timings::FrameTimings::new(1);
        mailbox.recycle_shell(shell);
    }

    #[test]
    fn wait_for_publication_reports_a_pending_frame_without_taking_it() {
        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot(3));
        assert!(mailbox.wait_for_publication());
        assert!(
            mailbox.wait_for_publication(),
            "waiting does not consume the publication"
        );
        assert_eq!(mailbox.take_latest().map(|s| s.frame_id), Some(3));
    }

    #[test]
    fn a_timed_wait_times_out_with_nothing_pending() {
        let mailbox = FrameMailbox::new();
        assert_eq!(
            mailbox.wait_for_publication_within(Some(Duration::from_millis(5))),
            Publication::TimedOut
        );
        publish(&mailbox, snapshot(1));
        assert_eq!(
            mailbox.wait_for_publication_within(Some(Duration::ZERO)),
            Publication::Pending,
            "a pending frame is reported before the timeout is checked"
        );
        mailbox.take_latest();
        mailbox.shutdown();
        assert_eq!(
            mailbox.wait_for_publication_within(Some(Duration::ZERO)),
            Publication::Shutdown,
            "shutdown is reported before the timeout is checked"
        );
    }

    #[test]
    fn a_blocked_waiter_wakes_on_publish() {
        let mailbox = Arc::new(FrameMailbox::new());
        let consumer = Arc::clone(&mailbox);
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            tx.send(consumer.wait_for_publication()).unwrap();
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "the waiter must block while the slot is empty",
        );
        publish(&mailbox, snapshot(42));
        assert!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("the waiter wakes after publish")
        );
        handle.join().unwrap();
        assert_eq!(
            mailbox.take_latest().map(|s| s.frame_id),
            Some(42),
            "the woken waiter did not take the frame"
        );
    }

    #[test]
    fn shutdown_wakes_a_blocked_waiter_with_false() {
        let mailbox = Arc::new(FrameMailbox::new());
        let consumer = Arc::clone(&mailbox);
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            tx.send(consumer.wait_for_publication()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
        mailbox.shutdown();
        assert!(
            !rx.recv_timeout(Duration::from_secs(5))
                .expect("shutdown must wake the parked waiter"),
            "a shutdown wake with an empty slot returns false so the loop exits"
        );
        handle.join().unwrap();
    }

    #[test]
    fn wait_after_shutdown_returns_false_immediately() {
        let mailbox = FrameMailbox::new();
        mailbox.shutdown();
        assert!(!mailbox.wait_for_publication());
    }

    #[test]
    fn a_frame_pending_at_shutdown_is_reported_before_false() {
        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot(9));
        mailbox.shutdown();
        assert!(
            mailbox.wait_for_publication(),
            "a queued frame drains even after shutdown is requested"
        );
        assert_eq!(mailbox.take_latest().map(|s| s.frame_id), Some(9));
        assert!(
            !mailbox.wait_for_publication(),
            "once drained, shutdown takes over"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_frame_published_between_wait_and_take_is_marked_swapped() {
        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot(1));
        assert!(mailbox.wait_for_publication());
        // The render thread acquires here; the UI thread publishes meanwhile.
        publish(&mailbox, snapshot(2));
        let taken = mailbox.take_latest().expect("frame 2");
        assert_eq!(taken.frame_id, 2);
        assert!(taken.timings.swapped_after_acquire);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn the_awaited_frame_is_not_marked_swapped() {
        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot(1));
        assert!(mailbox.wait_for_publication());
        assert!(
            !mailbox
                .take_latest()
                .expect("frame 1")
                .timings
                .swapped_after_acquire
        );
        publish(&mailbox, snapshot(2));
        assert!(
            !mailbox
                .take_latest()
                .expect("frame 2")
                .timings
                .swapped_after_acquire,
            "a take with no wait before it compares against nothing"
        );
    }

    #[test]
    fn taken_surface_riders_are_not_delivered_again() {
        let mailbox = FrameMailbox::new();
        let mut first = snapshot(1);
        first.viewport = Size::new(320.0, 240.0);
        first.pending_geometry = Some(test_geometry(320, 240));
        first.present_mode = Some(PresentMode::Fifo);
        publish(&mailbox, first);

        let riders = mailbox.take_surface_riders();
        assert_eq!(riders.pending_geometry, Some(test_geometry(320, 240)));
        assert_eq!(riders.present_mode, Some(PresentMode::Fifo));
        assert_eq!(riders.viewport, Size::new(320.0, 240.0));
        let again = mailbox.take_surface_riders();
        assert!(
            again.pending_geometry.is_none() && again.present_mode.is_none(),
            "riders are moved out, so a second take finds none"
        );
        let taken = mailbox.take_latest().expect("frame 1");
        assert_eq!(
            taken.pending_geometry, None,
            "the composite never re-applies a taken rider"
        );
        assert_eq!(taken.present_mode, None);
    }

    #[test]
    fn forced_full_damage_stays_unless_a_taken_resize_subsumes_it() {
        let mut mode_change = snapshot(1);
        mode_change.present_mode = Some(PresentMode::Fifo);
        mode_change.force_full_damage = Some(FullDamageReason::InitialFrame);
        let riders = SurfaceRiders::take_from(&mut mode_change);
        assert_eq!(riders.present_mode, Some(PresentMode::Fifo));
        assert_eq!(
            mode_change.force_full_damage,
            Some(FullDamageReason::InitialFrame),
            "forced full damage does not reconfigure, so it stays on the snapshot"
        );

        let mut resize = snapshot(2);
        resize.pending_geometry = Some(test_geometry(320, 240));
        resize.force_full_damage = Some(FullDamageReason::InitialFrame);
        let riders = SurfaceRiders::take_from(&mut resize);
        assert_eq!(riders.pending_geometry, Some(test_geometry(320, 240)));
        assert_eq!(
            resize.force_full_damage, None,
            "the resize forces full damage for its viewport and subsumes it, as in V0"
        );
    }

    #[test]
    fn a_publication_displacing_taken_riders_folds_nothing_stale() {
        let mailbox = FrameMailbox::new();
        let mut first = snapshot(1);
        first.pending_geometry = Some(test_geometry(320, 240));
        publish(&mailbox, first);
        assert!(mailbox.take_surface_riders().pending_geometry.is_some());
        // The UI thread publishes while the render thread configures.
        let displaced = publish(&mailbox, snapshot(2)).expect("frame 1 was pending");
        assert_eq!(displaced.frame_id, 1);
        let taken = mailbox.take_latest().expect("frame 2");
        assert_eq!(taken.frame_id, 2);
        assert_eq!(
            taken.pending_geometry, None,
            "the resize already applied is not folded into frame 2"
        );
        // A rider published after the take still arrives.
        let mut third = snapshot(3);
        third.pending_geometry = Some(test_geometry(640, 480));
        publish(&mailbox, third);
        assert_eq!(
            mailbox.take_surface_riders().pending_geometry,
            Some(test_geometry(640, 480))
        );
    }

    #[test]
    fn a_settled_take_hands_back_late_riders_and_keeps_the_frame_pending() {
        let mailbox = FrameMailbox::new();
        let mut late = snapshot(2);
        late.pending_geometry = Some(test_geometry(640, 480));
        publish(&mailbox, late);
        // A resize published during the configure or the acquire: the take
        // hands it back instead of the frame.
        let riders = mailbox
            .take_latest_settled()
            .expect_err("a resize rides frame 2");
        assert_eq!(riders.pending_geometry, Some(test_geometry(640, 480)));
        let taken = mailbox
            .take_latest_settled()
            .expect("its riders were moved off")
            .expect("frame 2 stayed pending");
        assert_eq!(taken.frame_id, 2);
        assert_eq!(taken.pending_geometry, None, "never applied twice");
        assert!(matches!(mailbox.take_latest_settled(), Ok(None)));
    }

    #[test]
    fn a_settled_take_hands_back_a_late_present_mode_rider() {
        // PF-6: a present-mode change reconfigures the surface too, so a
        // publication carrying only that rider is not settled either.
        let mailbox = FrameMailbox::new();
        let mut late = snapshot(2);
        late.present_mode = Some(PresentMode::Immediate);
        publish(&mailbox, late);
        let riders = mailbox
            .take_latest_settled()
            .expect_err("a present mode rides frame 2");
        assert_eq!(riders.present_mode, Some(PresentMode::Immediate));
        assert_eq!(riders.pending_geometry, None);
        let taken = mailbox
            .take_latest_settled()
            .expect("its rider was moved off")
            .expect("frame 2 stayed pending");
        assert_eq!(taken.frame_id, 2);
        assert_eq!(taken.present_mode, None, "never applied twice");
    }
}

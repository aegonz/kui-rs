//! Per-window overlay-band emitter table (`WFX1a`, look/motion design §3.3–§3.4,
//! amended 2026-11-26).
//!
//! Closed-form overlay-band effects ([`EmitterRec`]) run in the renderer's
//! overlay band (`Layer::Overlay`) without touching the retained target and
//! without per-frame CPU writes:
//!
//! - **Synchronized frame clock (`FrameDelta::target.host_ns`):** [`Band::play`]
//!   ignores any caller `start_ns` field on [`EmitterRec`] and stamps
//!   `start_time_ns = delta.target.host_ns` on the first frame that publishes it
//!   (no lead-in period yet; one-period lead-in arrives with `AC1`). Inside
//!   [`Phases::frame_sampled`] with a band, if the caller left
//!   `delta.target.host_ns == 0`, `kui-core` derives a monotonic `host_ns`
//!   from `sample_time` so S-anim and overlay-band clocks always agree (a
//!   frame with no band derives none: nothing reads it). Expiry compares
//!   `delta.target.host_ns >= earliest_end_ns` in O(1) on intermediate frames;
//!   an unsampled [`Phases::frame`] retires finite one-shots and hides looping
//!   emitters immediately so `wants_frame()` never wedges.
//! - **Finite one-shot budgets & open looping:** finite one-shots keep
//!   `life_ms <= MAX_ONESHOT_LIFE_MS` (1,200 ms), `count: 0 -> refused`, and
//!   at most [`MAX_WINDOW_EMITTERS`] (64) simultaneous finite one-shots per
//!   window (evicting the oldest finite one-shot when full). Looping emitters
//!   ([`EmitterRec::looping`]) are open to all callers (`Lease`, `ActionCx`, `PropsCx`)
//!   with **no 64-slot policy cap** — capacity grows at registration only,
//!   never on a steady frame. Total expanded GPU instances stay within
//!   [`MAX_WINDOW_PARTICLES`] (4,096).
//! - **Zero intermediate `FrameDelta` writes:** the single window-owned
//!   `Layer::Overlay` emitter segment is written only when the visible emitter
//!   set changes or on a `FULL` frame / replay.
//! - **Policy, occlusion, and perceptual-step pacing:** [`MotionMode::Off`]
//!   refuses/drops finite one-shots and hides looping emitters without
//!   destroying them (matching `S-anim`); [`MotionMode::Calm`] and opt-in
//!   idle timeout hide looping emitters while keeping finite one-shots alive.
//!   When occluded (`Phases::set_occluded(true)`), looping emitters stop 100%
//!   (zero frames, zero wakes) and resume cleanly on un-occlusion. When alone
//!   and visible, looping emitters wake conservatively on perceptual steps
//!   (`0.25` device px or `1 / 255` alpha) with no fixed 33 ms / 67 ms cap.
//! - **O(band) unmount cleanup:** unmounting a subtree scans live band entries
//!   once via `!table.contains(entry.owner)`.

#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use kui_records::{EmitterRec, FrameDelta, Layer, RowIndex, SegmentHeader, SegmentId};

use crate::anim::MotionMode;
use crate::node::{NodeId, NodeTable};
use crate::phase::{DemandClass, Phases};

/// Maximum simultaneously active finite one-shot overlay-band emitters per
/// window (§3.4). Looping emitters ([`EmitterRec::looping`]) have no 64-slot cap and
/// grow capacity at registration only.
pub const MAX_WINDOW_EMITTERS: usize = 64;

/// Maximum simultaneously active expanded particle/ring GPU instances per
/// window (§3.4).
pub const MAX_WINDOW_PARTICLES: u32 = 4_096;

/// Maximum lifetime in milliseconds for a finite one-shot overlay-band emitter
/// (§3.4). Finite plays above this ceiling are refused.
pub const MAX_ONESHOT_LIFE_MS: u16 = 1_200;

/// Snapshot of a window's overlay-band emitter occupancy and budget counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BandStats {
    /// Currently registered emitters (including hidden/paused looping
    /// registrations).
    pub live_emitters: usize,
    /// Sum of `draw_instances()` across currently registered emitters.
    pub live_particles: u32,
    /// Total finite one-shots evicted because all [`MAX_WINDOW_EMITTERS`]
    /// one-shot slots were full at [`Band::play`].
    pub evicted_oneshots: u64,
    /// Total [`Band::play`] calls skipped because adding the emitter would
    /// exceed [`MAX_WINDOW_PARTICLES`].
    pub skipped_over_budget: u64,
}

/// Outcome of [`BandTable::play`], returning whether an accepted entry is
/// looping and how `owner`'s looping count changed (`-1`, `0`, or `+1`; F-631).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BandPlay {
    Refused,
    Accepted { is_ambient: bool, ambient_delta: i8 },
}

#[derive(Debug, Clone, Copy)]
struct BandEntry {
    owner: NodeId,
    slot: u8,
    is_ambient: bool,
    stamped: bool,
    particles: u32,
    seq: u64,
    end_ns: u64,
    /// Conservative perceptual-step interval for looping emitters (`None` for
    /// one-shots or static loops whose output never perceptually changes).
    loop_step: Option<Duration>,
    /// Earliest planned `Instant` at which this looping entry earns a wake of
    /// its own (`None` before first sample or if static).
    next_due: Option<Instant>,
    /// `true` until this looping entry has been observed on its first frame
    /// after registration or un-occlusion.
    needs_initial: bool,
    /// A loop: `true` while `owner` is scrolled or clipped out of view
    /// (`N6`: culled loops request zero frames and are omitted from the
    /// published band). A finite one-shot: `true` while `owner` is hidden by
    /// an ancestor's Measure (F-622: no frame, not published).
    culled: bool,
    rec: EmitterRec,
}

/// Compute a conservative perceptual-step wake interval for a looping
/// ([`EmitterRec::looping`]) [`EmitterRec`] at window device `scale`, delegating
/// directly to [`EmitterRec::loop_step_ns`] so `kui-core` and `kui-render`
/// share one perceptual-step bound (`0.25` device px geometry / `1/255` alpha,
/// `MIN_AMBIENT_PERIOD_S`, and `EmitterShape::Spark` capsule reach).
///
/// Returns `None` if neither geometry nor alpha can ever change perceptually.
fn conservative_loop_step(rec: &EmitterRec, scale: f32) -> Option<Duration> {
    let s = if scale.is_finite() && scale > 1.0 {
        scale
    } else {
        1.0
    };
    let ns = rec.loop_step_ns(s);
    if ns == 0 || ns == u64::MAX {
        None
    } else {
        Some(Duration::from_nanos(ns))
    }
}

/// Whether loop `new` differs from `old` at most in its anchor, its
/// palette slot and its start (which core owns): the same emitter moved
/// or recoloured, which [`BandTable::play`] updates in place.
fn moved_only(old: &EmitterRec, new: &EmitterRec) -> bool {
    let bits = |p: [f32; 4]| p.map(f32::to_bits);
    let place = kui_records::flags::EMITTER_PALETTE_MASK;
    bits(old.p0) == bits(new.p0)
        && bits(old.p1) == bits(new.p1)
        && old.seed == new.seed
        && old.timing == new.timing
        && old.row == new.row
        && old.flags & !place == new.flags & !place
}

/// Single swappable overlay-band loop-pacing policy function (mirroring
/// `loop_next_wake_policy` in `anim.rs`): given a looping emitter's
/// conservative perceptual step and the planned time `last_drawn_at`, returns
/// the earliest planned `Instant` at which the emitter earns a wake of its own.
fn band_loop_next_wake_policy(step: Option<Duration>, last_drawn_at: Instant) -> Option<Instant> {
    step.and_then(|dt| last_drawn_at.checked_add(dt))
}

/// Per-window overlay-band emitter table stored inside `Box<AnimState>`.
///
/// Pre-reserved for [`MAX_WINDOW_EMITTERS`] entries (so steady-frame one-shot
/// play, restart, eviction, retire, unmount, expiry prune, publish, and replay
/// allocate zero heap blocks). Looping emitters may grow capacity at
/// registration time only, never on a steady frame.
#[derive(Debug)]
pub(crate) struct BandTable {
    entries: Vec<BandEntry>,
    ambient_count: usize,
    /// Number of non-culled looping emitters currently in view (`N6`).
    visible_ambient_count: usize,
    /// Finite one-shots whose owner is hidden (F-622).
    hidden_oneshots: usize,
    live_particles: u32,
    next_seq: u64,
    evicted_oneshots: u64,
    skipped_over_budget: u64,
    segment_id: Option<SegmentId>,
    published: bool,
    published_ambient_visible: bool,
    /// `true` after an unsampled [`Phases::frame`] hid loops so untimed hosts
    /// never spin `wants_frame()` (`N2b`).
    unsampled_hidden: bool,
    dirty: bool,
    /// `true` whenever at least one entry has `!entry.stamped`.
    has_unstamped: bool,
    /// Earliest `end_ns` across stamped finite one-shots (`u64::MAX` if none).
    earliest_end_ns: u64,
    /// Earliest cached perceptual-step wake deadline across visible loops.
    earliest_loop_due: Option<Instant>,
    /// Whether any visible looping entry owes its initial draw/sample.
    any_loop_needs_initial: bool,
    /// Reusable publish sort scratch (grown at registration only, never steady).
    emit_order: Vec<(u64, u32)>,
    /// Reusable publish record scratch (grown at registration only, never steady).
    emit_recs: Vec<EmitterRec>,
    /// A `Props` body played or retired an emitter in this pass, and whether
    /// an accepted play was ambient: kept here, so the pass reads them once,
    /// not after every body (review P3).
    props_touched: bool,
    props_accepted_ambient: bool,
}

impl BandTable {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::with_capacity(MAX_WINDOW_EMITTERS),
            ambient_count: 0,
            visible_ambient_count: 0,
            hidden_oneshots: 0,
            live_particles: 0,
            next_seq: 0,
            evicted_oneshots: 0,
            skipped_over_budget: 0,
            segment_id: None,
            published: false,
            published_ambient_visible: false,
            unsampled_hidden: false,
            dirty: false,
            has_unstamped: false,
            earliest_end_ns: u64::MAX,
            earliest_loop_due: None,
            any_loop_needs_initial: false,
            emit_order: Vec::with_capacity(MAX_WINDOW_EMITTERS),
            emit_recs: Vec::with_capacity(MAX_WINDOW_EMITTERS),
            props_touched: false,
            props_accepted_ambient: false,
        }
    }

    /// Record a `Props` body's accepted play or retire.
    pub(crate) const fn note_props_touch(&mut self, ambient: bool) {
        self.props_touched = true;
        self.props_accepted_ambient |= ambient;
    }

    /// The pass's touch flags (touched, accepted an ambient play), cleared.
    pub(crate) const fn take_props_touch(&mut self) -> (bool, bool) {
        let flags = (self.props_touched, self.props_accepted_ambient);
        self.props_touched = false;
        self.props_accepted_ambient = false;
        flags
    }

    #[inline]
    pub(crate) const fn has_entries_or_published(&self) -> bool {
        !self.entries.is_empty() || self.dirty || self.published
    }

    #[inline]
    pub(crate) const fn has_ambient(&self) -> bool {
        self.ambient_count > 0
    }

    #[inline]
    pub(crate) const fn ambient_count(&self) -> usize {
        self.ambient_count
    }

    #[inline]
    pub(crate) const fn has_visible_ambient(&self) -> bool {
        self.visible_ambient_count > 0
    }

    #[inline]
    pub(crate) const fn is_unsampled_hidden(&self) -> bool {
        self.unsampled_hidden
    }

    #[inline]
    pub(crate) const fn has_oneshots(&self) -> bool {
        self.entries.len() > self.ambient_count
    }

    /// Whether a finite one-shot is live on a shown owner (F-622): only
    /// those ask for frames and are published.
    #[inline]
    const fn has_shown_oneshots(&self) -> bool {
        self.entries.len() > self.ambient_count + self.hidden_oneshots
    }

    /// Whether a play waits for its first publish (and its stamp).
    #[inline]
    pub(crate) const fn has_unstamped(&self) -> bool {
        self.has_unstamped
    }

    #[inline]
    pub(crate) const fn segment_id(&self) -> Option<SegmentId> {
        self.segment_id
    }

    #[inline]
    pub(crate) fn contains(&self, owner: NodeId, slot: u8) -> bool {
        self.find(owner, slot).is_some()
    }

    #[inline]
    pub(crate) const fn stats(&self) -> BandStats {
        BandStats {
            live_emitters: self.entries.len(),
            live_particles: self.live_particles,
            evicted_oneshots: self.evicted_oneshots,
            skipped_over_budget: self.skipped_over_budget,
        }
    }

    /// Whether the band needs `lanes_with_anim` / `publish_band` on the next
    /// frame (`WFX1a R7`: false when all emitters are hidden/paused/occluded/
    /// culled and nothing is dirty or waiting for a hide frame).
    pub(crate) const fn needs_frame_pass(
        &self,
        occluded: bool,
        effective_mode: MotionMode,
        idle_timed_out: bool,
        has_idle_timeout: bool,
    ) -> bool {
        if self.dirty || self.has_oneshots() {
            return true;
        }
        if occluded {
            return false;
        }
        if self.unsampled_hidden {
            return self.published_ambient_visible;
        }
        if self.visible_ambient_count > 0 {
            if matches!(effective_mode, MotionMode::Full) && !idle_timed_out {
                return !self.published_ambient_visible
                    || self.any_loop_needs_initial
                    || self.earliest_loop_due.is_some()
                    || has_idle_timeout;
            }
            return self.published_ambient_visible;
        }
        self.published
    }

    fn find(&self, owner: NodeId, slot: u8) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.owner == owner && e.slot == slot)
    }

    fn find_oldest_oneshot(&self) -> Option<usize> {
        let mut best: Option<(usize, u64)> = None;
        for (i, e) in self.entries.iter().enumerate() {
            if !e.is_ambient {
                match best {
                    None => best = Some((i, e.seq)),
                    Some((_, best_seq)) if e.seq < best_seq => best = Some((i, e.seq)),
                    _ => {}
                }
            }
        }
        best.map(|(i, _)| i)
    }

    fn recompute_caches(&mut self) {
        let mut earliest_end = u64::MAX;
        let mut has_unstamped = false;
        let mut visible_ambient = 0usize;
        let mut hidden_oneshots = 0usize;
        let mut earliest_due: Option<Instant> = None;
        let mut any_initial = false;
        for e in &self.entries {
            hidden_oneshots += usize::from(!e.is_ambient && e.culled);
            if !e.stamped {
                has_unstamped = true;
            }
            if !e.is_ambient && e.stamped && e.end_ns < earliest_end {
                earliest_end = e.end_ns;
            }
            if e.is_ambient && !e.culled {
                visible_ambient += 1;
                any_initial |= e.needs_initial;
                if let Some(d) = e.next_due {
                    earliest_due = Some(match earliest_due {
                        Some(cur) => cur.min(d),
                        None => d,
                    });
                }
            }
        }
        self.earliest_end_ns = earliest_end;
        self.has_unstamped = has_unstamped;
        self.visible_ambient_count = visible_ambient;
        self.hidden_oneshots = hidden_oneshots;
        self.earliest_loop_due = earliest_due;
        self.any_loop_needs_initial = any_initial;
    }

    /// Recompute conservative perceptual-step intervals after a window display
    /// scale change (`N9`).
    pub(crate) fn on_scale_change(&mut self, scale: f32) {
        if self.ambient_count == 0 {
            return;
        }
        for e in &mut self.entries {
            if e.is_ambient {
                e.loop_step = conservative_loop_step(&e.rec, scale);
            }
        }
    }

    /// Update out-of-view culling for looping band emitters (`N6`).
    /// Returns `true` if any looping emitter changed visibility.
    pub(crate) fn update_visibility(&mut self, mut is_visible: impl FnMut(NodeId) -> bool) -> bool {
        if self.ambient_count == 0 {
            return false;
        }
        let mut changed = false;
        for e in &mut self.entries {
            if e.is_ambient {
                let next_culled = !is_visible(e.owner);
                if next_culled != e.culled {
                    e.culled = next_culled;
                    if next_culled {
                        e.needs_initial = false;
                        e.next_due = None;
                    } else {
                        e.needs_initial = true;
                        e.next_due = None;
                    }
                    changed = true;
                }
            }
        }
        if changed {
            self.dirty = true;
            self.recompute_caches();
            self.debug_assert_invariants();
        }
        changed
    }

    /// Update out-of-view culling for looping band emitters owned by `owner`
    /// alone (F-631). Returns `true` if any entry's visibility changed; the
    /// caller runs [`Self::finish_visibility_sync`] once after the pass.
    pub(crate) fn retest_node(&mut self, owner: NodeId, in_view: bool) -> bool {
        if self.ambient_count == 0 {
            return false;
        }
        let next_culled = !in_view;
        let mut changed = false;
        for e in &mut self.entries {
            if e.is_ambient && e.owner == owner && next_culled != e.culled {
                e.culled = next_culled;
                if next_culled {
                    e.needs_initial = false;
                    e.next_due = None;
                } else {
                    e.needs_initial = true;
                    e.next_due = None;
                }
                changed = true;
            }
        }
        changed
    }

    /// Recompute caches and mark the band dirty after a scoped visibility pass
    /// flipped at least one looping emitter (F-631).
    pub(crate) fn finish_visibility_sync(&mut self) {
        self.dirty = true;
        self.recompute_caches();
        self.debug_assert_invariants();
    }

    /// Debug builds: every looping band emitter's `culled` matches
    /// `!is_visible(owner)` (F-631).
    #[cfg(debug_assertions)]
    pub(crate) fn debug_assert_visibility_fresh(&self, mut is_visible: impl FnMut(NodeId) -> bool) {
        for e in &self.entries {
            if e.is_ambient {
                let in_view = is_visible(e.owner);
                debug_assert_eq!(
                    e.culled, !in_view,
                    "band loop on {:?} slot {} has stale visibility after scoped sync",
                    e.owner, e.slot
                );
            }
        }
    }

    /// Debug builds: invoke `f` once for each live looping band emitter's owner
    /// (F-631).
    #[cfg(debug_assertions)]
    pub(crate) fn for_each_ambient_owner(&self, mut f: impl FnMut(NodeId)) {
        for e in &self.entries {
            if e.is_ambient {
                f(e.owner);
            }
        }
    }

    /// Hide or show each finite one-shot by `is_hidden(owner)` (F-622): an
    /// owner a parent's Measure stopped measuring. A hidden one-shot not yet
    /// drawn is dropped, as under a cover (review S3), so it never plays
    /// late; a drawn one leaves the published band and asks for no frame,
    /// and expires in `prune_expired` on any frame that runs. On show it
    /// is published again at its own start, so it goes on at its time.
    /// Returns whether the published set changes.
    pub(crate) fn update_hidden(&mut self, mut is_hidden: impl FnMut(NodeId) -> bool) -> bool {
        if !self.has_oneshots() {
            return false;
        }
        let mut changed = false;
        let mut i = 0;
        while i < self.entries.len() {
            let e = &mut self.entries[i];
            if !e.is_ambient {
                let hidden = is_hidden(e.owner);
                if hidden && !e.stamped {
                    self.remove_at(i);
                    changed = true;
                    continue;
                }
                if hidden != e.culled {
                    e.culled = hidden;
                    changed = true;
                }
            }
            i += 1;
        }
        if changed {
            self.dirty = true;
            self.recompute_caches();
            self.debug_assert_invariants();
        }
        changed
    }

    /// Whether a one-shot is hidden (F-622): only then can a show change one
    /// (F-621).
    pub(crate) const fn has_hidden_oneshots(&self) -> bool {
        self.hidden_oneshots > 0
    }

    /// Whether [`Self::update_hidden`] would change nothing: each
    /// one-shot's cull bit is `is_hidden(owner)`'s, and none hidden is
    /// unstamped (F-621, debug builds).
    #[cfg(debug_assertions)]
    pub(crate) fn hidden_is_fresh(&self, mut is_hidden: impl FnMut(NodeId) -> bool) -> bool {
        self.entries.iter().all(|e| {
            e.is_ambient || {
                let hidden = is_hidden(e.owner);
                hidden == e.culled && (e.stamped || !hidden)
            }
        })
    }

    /// Wake looping band emitters previously hidden by an unsampled
    /// [`Phases::frame`] when a timed `frame_sampled` resumes (`N2b`).
    pub(crate) fn resume_from_unsampled(&mut self, mode: MotionMode) {
        if !self.unsampled_hidden {
            return;
        }
        self.unsampled_hidden = false;
        if mode == MotionMode::Full && self.visible_ambient_count > 0 {
            for e in &mut self.entries {
                if e.is_ambient && !e.culled {
                    e.needs_initial = true;
                    e.next_due = None;
                }
            }
            if !self.published_ambient_visible {
                self.dirty = true;
            }
            self.recompute_caches();
        }
    }

    fn ensure_scratch_capacity(&mut self, needed: usize) {
        if self.emit_order.capacity() < needed {
            self.emit_order.reserve(needed - self.emit_order.len());
        }
        if self.emit_recs.capacity() < needed {
            self.emit_recs.reserve(needed - self.emit_recs.len());
        }
    }

    fn debug_assert_invariants(&self) {
        #[cfg(debug_assertions)]
        {
            let mut ambient = 0usize;
            let mut visible_ambient = 0usize;
            let mut hidden_oneshots = 0usize;
            let mut particles = 0u32;
            let mut earliest_end = u64::MAX;
            for e in &self.entries {
                hidden_oneshots += usize::from(!e.is_ambient && e.culled);
                if e.is_ambient {
                    ambient += 1;
                    if !e.culled {
                        visible_ambient += 1;
                    }
                } else if e.stamped && e.end_ns < earliest_end {
                    earliest_end = e.end_ns;
                }
                particles += e.particles;
            }
            debug_assert_eq!(
                self.ambient_count, ambient,
                "BandTable::ambient_count drifted"
            );
            debug_assert_eq!(
                self.visible_ambient_count, visible_ambient,
                "BandTable::visible_ambient_count drifted"
            );
            debug_assert_eq!(
                self.hidden_oneshots, hidden_oneshots,
                "BandTable::hidden_oneshots drifted"
            );
            debug_assert_eq!(
                self.live_particles, particles,
                "BandTable::live_particles drifted"
            );
            debug_assert_eq!(
                self.earliest_end_ns, earliest_end,
                "BandTable::earliest_end_ns drifted"
            );
        }
    }

    /// Insert or restart `(owner, slot)` with `rec` under effective
    /// `motion_mode`, `occluded`, and device `scale`.
    ///
    /// Ignores any caller `start_ns` on `rec` and stamps `start_time_ns` from
    /// `delta.target.host_ns` when first published.
    ///
    /// Refuses a finite one-shot under [`MotionMode::Off`] or while
    /// `occluded` (review S3: a covered window cannot show it, and stamping it
    /// at the first frame back would play a stale burst in full).
    #[expect(
        clippy::too_many_arguments,
        reason = "the window state `play` admits against, passed by value from one call site"
    )]
    pub(crate) fn play(
        &mut self,
        owner: NodeId,
        slot: u8,
        mut rec: EmitterRec,
        motion_mode: MotionMode,
        occluded: bool,
        scale: f32,
        reserve_segment: impl FnOnce() -> Option<SegmentId>,
    ) -> BandPlay {
        if rec.kind().is_none() {
            return BandPlay::Refused;
        }
        let particles = rec.draw_instances();
        if particles == 0 {
            return BandPlay::Refused;
        }
        let life_ms = rec.life_ms();
        // Only `EmitterRec::looping` loops (R4-4 M2): a zero life without
        // the loop bit has already expired, so it is refused like any record
        // that draws nothing.
        let is_ambient = rec.is_looping();
        if !is_ambient
            && (life_ms == 0
                || motion_mode == MotionMode::Off
                || occluded
                || life_ms > MAX_ONESHOT_LIFE_MS)
        {
            return BandPlay::Refused;
        }
        // Core owns the start timestamp; clear any caller value until publish.
        rec.set_start_time_ns(0);
        let loop_step = if is_ambient {
            conservative_loop_step(&rec, scale)
        } else {
            None
        };

        if let Some(idx) = self.find(owner, slot) {
            return self.replace_entry(
                idx,
                owner,
                slot,
                rec,
                particles,
                is_ambient,
                loop_step,
                motion_mode,
                occluded,
            );
        }

        let oneshot_count = self.entries.len() - self.ambient_count;
        if !is_ambient && oneshot_count >= MAX_WINDOW_EMITTERS {
            return self.evict_and_insert_oneshot(owner, slot, rec, particles);
        }

        if self.live_particles + particles > MAX_WINDOW_PARTICLES {
            self.skipped_over_budget += 1;
            return BandPlay::Refused;
        }
        if self.segment_id.is_none() {
            let Some(seg_id) = reserve_segment() else {
                return BandPlay::Refused;
            };
            self.segment_id = Some(seg_id);
        }

        self.next_seq += 1;
        self.entries.push(BandEntry {
            owner,
            slot,
            is_ambient,
            stamped: false,
            particles,
            seq: self.next_seq,
            end_ns: u64::MAX,
            loop_step,
            next_due: None,
            needs_initial: is_ambient,
            culled: false,
            rec,
        });
        self.ensure_scratch_capacity(self.entries.len());
        self.live_particles += particles;
        if is_ambient {
            self.ambient_count += 1;
            self.visible_ambient_count += 1;
            self.any_loop_needs_initial = true;
            self.unsampled_hidden = false;
        }
        self.has_unstamped = true;
        if !is_ambient || (!occluded && (motion_mode == MotionMode::Full || self.published)) {
            self.dirty = true;
        }
        self.debug_assert_invariants();
        BandPlay::Accepted {
            is_ambient,
            ambient_delta: i8::from(is_ambient),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the entry fields `play` already computed, moved in without a temporary"
    )]
    fn replace_entry(
        &mut self,
        idx: usize,
        owner: NodeId,
        slot: u8,
        rec: EmitterRec,
        particles: u32,
        is_ambient: bool,
        loop_step: Option<Duration>,
        motion_mode: MotionMode,
        occluded: bool,
    ) -> BandPlay {
        let old = self.entries[idx];
        if old.is_ambient && is_ambient && old.stamped && moved_only(&old.rec, &rec) {
            return self.move_loop(idx, rec, motion_mode, occluded);
        }
        let candidate_particles = self.live_particles - old.particles + particles;
        if candidate_particles > MAX_WINDOW_PARTICLES {
            self.skipped_over_budget += 1;
            return BandPlay::Refused;
        }
        self.next_seq += 1;
        self.entries[idx] = BandEntry {
            owner,
            slot,
            is_ambient,
            stamped: false,
            particles,
            seq: self.next_seq,
            end_ns: u64::MAX,
            loop_step,
            next_due: None,
            needs_initial: is_ambient,
            culled: false,
            rec,
        };
        self.live_particles = candidate_particles;
        if old.is_ambient && !is_ambient {
            self.ambient_count -= 1;
        } else if !old.is_ambient && is_ambient {
            self.ambient_count += 1;
        }
        if is_ambient {
            self.unsampled_hidden = false;
        }
        if !old.is_ambient
            || !is_ambient
            || (!occluded && (motion_mode == MotionMode::Full || self.published_ambient_visible))
        {
            self.dirty = true;
        }
        self.recompute_caches();
        self.debug_assert_invariants();
        BandPlay::Accepted {
            is_ambient,
            ambient_delta: i8::from(is_ambient) - i8::from(old.is_ambient),
        }
    }

    /// Update the stamped loop at `idx` in place to `rec`, which differs
    /// from it only in its anchor or palette slot ([`moved_only`]): a
    /// resized control's drift, or one recoloured through another block.
    /// The loop keeps its start, so its phase goes on (review S3: a
    /// replace would restart it at age 0, and a live resize would hold it
    /// there).
    fn move_loop(
        &mut self,
        idx: usize,
        mut rec: EmitterRec,
        motion_mode: MotionMode,
        occluded: bool,
    ) -> BandPlay {
        let entry = &mut self.entries[idx];
        rec.set_start_time_ns(entry.rec.start_time_ns());
        if entry.rec != rec {
            entry.rec = rec;
            if !occluded && (motion_mode == MotionMode::Full || self.published_ambient_visible) {
                self.dirty = true;
            }
        }
        self.debug_assert_invariants();
        BandPlay::Accepted {
            is_ambient: true,
            ambient_delta: 0,
        }
    }

    fn evict_and_insert_oneshot(
        &mut self,
        owner: NodeId,
        slot: u8,
        rec: EmitterRec,
        particles: u32,
    ) -> BandPlay {
        let Some(victim_idx) = self.find_oldest_oneshot() else {
            self.skipped_over_budget += 1;
            return BandPlay::Refused;
        };
        let victim = self.entries[victim_idx];
        let candidate_particles = self.live_particles - victim.particles + particles;
        if candidate_particles > MAX_WINDOW_PARTICLES {
            self.skipped_over_budget += 1;
            return BandPlay::Refused;
        }
        self.evicted_oneshots += 1;
        self.live_particles = candidate_particles;
        self.next_seq += 1;
        self.entries[victim_idx] = BandEntry {
            owner,
            slot,
            is_ambient: false,
            stamped: false,
            particles,
            seq: self.next_seq,
            end_ns: u64::MAX,
            loop_step: None,
            next_due: None,
            needs_initial: false,
            culled: false,
            rec,
        };
        self.dirty = true;
        self.recompute_caches();
        self.debug_assert_invariants();
        BandPlay::Accepted {
            is_ambient: false,
            ambient_delta: 0,
        }
    }

    fn remove_at(&mut self, idx: usize) -> BandEntry {
        let removed = self.entries.swap_remove(idx);
        self.live_particles -= removed.particles;
        if removed.is_ambient {
            self.ambient_count -= 1;
        } else if removed.culled {
            self.hidden_oneshots -= 1;
        }
        removed
    }

    /// Retire one `(owner, slot)` emitter. Returns `Some(was_ambient)` if one
    /// was removed, or `None` if absent.
    pub(crate) fn retire(&mut self, owner: NodeId, slot: u8) -> Option<bool> {
        let idx = self.find(owner, slot)?;
        let removed = self.remove_at(idx);
        if self.entries.is_empty() && !self.published {
            self.dirty = false;
        } else if self.published || !removed.is_ambient {
            self.dirty = true;
        }
        self.recompute_caches();
        self.debug_assert_invariants();
        Some(removed.is_ambient)
    }

    /// Retire every emitter owned by `owner`. Returns `(removed, removed_ambient)`.
    pub(crate) fn retire_owner(&mut self, owner: NodeId) -> (usize, usize) {
        if self.entries.is_empty() {
            return (0, 0);
        }
        let mut removed = 0usize;
        let mut removed_ambient = 0usize;
        let mut removed_oneshot = false;
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].owner == owner {
                let e = self.remove_at(i);
                removed_ambient += usize::from(e.is_ambient);
                removed_oneshot |= !e.is_ambient;
                removed += 1;
            } else {
                i += 1;
            }
        }
        if removed > 0 {
            if self.entries.is_empty() && !self.published {
                self.dirty = false;
            } else if self.published || removed_oneshot {
                self.dirty = true;
            }
            self.recompute_caches();
            self.debug_assert_invariants();
        }
        (removed, removed_ambient)
    }

    /// Single `O(band)` pass after `NodeTable::unmount` (`WFX1a R4`): retires
    /// every emitter whose owner is no longer live in `table`. Returns
    /// `(removed, removed_ambient)`.
    pub(crate) fn retire_unmounted(&mut self, table: &NodeTable) -> (usize, usize) {
        if self.entries.is_empty() {
            return (0, 0);
        }
        let mut removed = 0usize;
        let mut removed_ambient = 0usize;
        let mut removed_oneshot = false;
        let mut i = 0;
        while i < self.entries.len() {
            if !table.contains(self.entries[i].owner) {
                let e = self.remove_at(i);
                removed_ambient += usize::from(e.is_ambient);
                removed_oneshot |= !e.is_ambient;
                removed += 1;
            } else {
                i += 1;
            }
        }
        if removed > 0 {
            if self.entries.is_empty() && !self.published {
                self.dirty = false;
            } else if self.published || removed_oneshot {
                self.dirty = true;
            }
            self.recompute_caches();
            self.debug_assert_invariants();
        }
        (removed, removed_ambient)
    }

    /// Apply an effective [`MotionMode`] change to the emitter table.
    ///
    /// Under `MotionMode::Off`, finite one-shots are dropped and looping
    /// emitters are **hidden** (not destroyed, matching `S-anim` — `WFX1a R6`).
    pub(crate) fn on_motion_mode(&mut self, mode: MotionMode) {
        match mode {
            MotionMode::Off => {
                let mut dropped_oneshot = false;
                let mut i = 0;
                while i < self.entries.len() {
                    if !self.entries[i].is_ambient {
                        self.remove_at(i);
                        dropped_oneshot = true;
                    } else {
                        self.entries[i].needs_initial = false;
                        self.entries[i].next_due = None;
                        i += 1;
                    }
                }
                if dropped_oneshot || self.published {
                    self.dirty = self.published;
                }
                self.recompute_caches();
                self.debug_assert_invariants();
            }
            MotionMode::Calm => {
                for e in &mut self.entries {
                    if e.is_ambient {
                        e.needs_initial = false;
                        e.next_due = None;
                    }
                }
                if self.published_ambient_visible {
                    self.dirty = true;
                }
                self.recompute_caches();
            }
            MotionMode::Full => {
                if self.visible_ambient_count > 0 {
                    for e in &mut self.entries {
                        if e.is_ambient && !e.culled {
                            e.needs_initial = true;
                            e.next_due = None;
                        }
                    }
                    if !self.published_ambient_visible {
                        self.dirty = true;
                    }
                    self.recompute_caches();
                }
            }
        }
    }

    /// Handle occlusion transitions: while `occluded == true`, looping
    /// emitters stop 100% (0 frames, 0 wakes) and finite one-shots not yet
    /// drawn are dropped (review S3); those already drawn expire in
    /// `prune_expired` on the first frame back. On un-occlusion, active
    /// visible loops resume cleanly on the first visible frame.
    pub(crate) fn on_occluded(&mut self, occluded: bool, mode: MotionMode) {
        if occluded && self.has_unstamped {
            let mut dropped = false;
            let mut i = 0;
            while i < self.entries.len() {
                let e = self.entries[i];
                if !e.is_ambient && !e.stamped {
                    self.remove_at(i);
                    dropped = true;
                } else {
                    i += 1;
                }
            }
            if dropped {
                if self.entries.is_empty() && !self.published {
                    self.dirty = false;
                }
                self.recompute_caches();
                self.debug_assert_invariants();
            }
        }
        if !occluded && mode == MotionMode::Full && self.visible_ambient_count > 0 {
            for e in &mut self.entries {
                if e.is_ambient && !e.culled {
                    e.needs_initial = true;
                    e.next_due = None;
                }
            }
            if self.has_unstamped || !self.published_ambient_visible {
                self.dirty = true;
            }
            self.recompute_caches();
        }
    }

    /// Wake idle-paused looping emitters under [`MotionMode::Full`] after
    /// non-synthetic user activity or when disabling the opt-in idle timeout.
    ///
    /// Strictly no-op when loops are already visible (`published_ambient_visible`),
    /// so pointer movement never resets running loop schedules (`N1`).
    pub(crate) fn on_ambient_wake(&mut self, mode: MotionMode) -> bool {
        if mode != MotionMode::Full
            || self.visible_ambient_count == 0
            || self.published_ambient_visible
        {
            return false;
        }
        for e in &mut self.entries {
            if e.is_ambient && !e.culled {
                e.needs_initial = true;
                e.next_due = None;
            }
        }
        self.dirty = true;
        self.recompute_caches();
        true
    }

    /// Whether the band requires a frame right now at `at` given `occluded` and
    /// `ambient_paused` (`N4`, `N6`, `N2b`).
    pub(crate) fn wants_frame(
        &self,
        at: Option<Instant>,
        occluded: bool,
        ambient_paused: bool,
    ) -> bool {
        // Review S3: a covered window draws nothing, so the band asks for no
        // frame; what is owed (a publish, an expiry) runs on the first frame
        // back, which the still-live one-shots and `dirty` then ask for.
        if occluded {
            return false;
        }
        if self.dirty || self.has_shown_oneshots() {
            return true;
        }
        if self.visible_ambient_count == 0 {
            return false;
        }
        if self.unsampled_hidden || ambient_paused {
            return self.published_ambient_visible;
        }
        if !self.published_ambient_visible || self.any_loop_needs_initial {
            return true;
        }
        self.earliest_loop_due
            .is_some_and(|due| at.is_some_and(|t| due <= t))
    }

    /// Highest [`DemandClass`] demanded by the band at `at` given `occluded`
    /// and `ambient_paused` (`N4`, `N6`, `N2b`).
    pub(crate) fn pending_class(
        &self,
        at: Option<Instant>,
        occluded: bool,
        ambient_paused: bool,
    ) -> DemandClass {
        if occluded {
            return DemandClass::None;
        }
        if self.has_shown_oneshots() {
            return DemandClass::Decorative;
        }
        if self.dirty {
            return self.dirty_class();
        }
        if self.visible_ambient_count == 0 {
            return DemandClass::None;
        }
        if self.unsampled_hidden || ambient_paused {
            return if self.published_ambient_visible {
                DemandClass::Ambient
            } else {
                DemandClass::None
            };
        }
        if !self.published_ambient_visible
            || self.any_loop_needs_initial
            || self
                .earliest_loop_due
                .is_some_and(|due| at.is_some_and(|t| due <= t))
        {
            DemandClass::Ambient
        } else {
            DemandClass::None
        }
    }

    /// The class of a pending publish (`dirty`) with no one-shot live
    /// (review M6). When visible loops remain and the last publish matches
    /// their visibility (it held nothing, or it held visible loops), the
    /// publish only adds or updates loops: Ambient work, the loops' own class.
    /// Otherwise it clears records the last publish drew that are not visible
    /// loops (an expired or retired one-shot, loops since hidden, or the last
    /// emitter gone): Decorative, the class of the one-shot work that left
    /// them.
    fn dirty_class(&self) -> DemandClass {
        if self.visible_ambient_count > 0 && self.published == self.published_ambient_visible {
            DemandClass::Ambient
        } else {
            DemandClass::Decorative
        }
    }

    /// Next **present** instant at which the band needs a frame (`None` when
    /// idle, occluded, or culled with no finite one-shots; `N4`, `N6`, `N11`).
    pub(crate) fn next_deadline(
        &self,
        now: Instant,
        occluded: bool,
        ambient_paused: bool,
        idle_hide_at: Option<Instant>,
    ) -> Option<Instant> {
        // Review S3: no deadline under a cover, not even for one-shots.
        if occluded {
            return None;
        }
        if self.dirty || self.has_shown_oneshots() {
            return Some(now);
        }
        if self.visible_ambient_count == 0 {
            return None;
        }
        if self.unsampled_hidden || ambient_paused {
            return self.published_ambient_visible.then_some(now);
        }
        if !self.published_ambient_visible || self.any_loop_needs_initial {
            return Some(now);
        }
        let mut dl = self.earliest_loop_due.map(|d| d.max(now));
        if let Some(hide_at) = idle_hide_at {
            let hide = hide_at.max(now);
            dl = Some(dl.map_or(hide, |cur| cur.min(hide)));
        }
        dl
    }

    /// Stamp any unstamped entries at `planned_ns` and compute their `end_ns`.
    /// Marks `dirty` if any entry is stamped while already published (`N2c`) so
    /// the GPU never retains `start_time_ns == 0`.
    fn stamp_pending(&mut self, planned_ns: u64) {
        if !self.has_unstamped {
            return;
        }
        let mut stamped_any = false;
        for e in &mut self.entries {
            if !e.stamped {
                e.rec.set_start_time_ns(planned_ns);
                e.end_ns = match e.rec.life_ns() {
                    Some(life_ns) => planned_ns.saturating_add(life_ns),
                    None => u64::MAX,
                };
                e.stamped = true;
                stamped_any = true;
                if !e.is_ambient && e.end_ns < self.earliest_end_ns {
                    self.earliest_end_ns = e.end_ns;
                }
            }
        }
        self.has_unstamped = false;
        if stamped_any && self.published {
            self.dirty = true;
        }
    }

    /// Prune expired finite one-shots at `planned_ns`, using an O(1) compare
    /// against `earliest_end_ns` to skip scanning on intermediate frames.
    fn prune_expired(&mut self, planned_ns: u64) {
        if planned_ns < self.earliest_end_ns {
            return;
        }
        let (mut pruned, mut pruned_shown) = (false, false);
        let mut i = 0;
        while i < self.entries.len() {
            let e = self.entries[i];
            if !e.is_ambient && e.stamped && planned_ns >= e.end_ns {
                self.remove_at(i);
                pruned = true;
                pruned_shown |= !e.culled;
            } else {
                i += 1;
            }
        }
        if pruned {
            // A hidden one-shot was not published (F-622): its expiry
            // rewrites nothing.
            self.dirty |= pruned_shown;
            self.recompute_caches();
            self.debug_assert_invariants();
        }
    }

    /// Retire ALL finite one-shots immediately on an unsampled frame where
    /// `delta.target.host_ns == 0` (`WFX1a R1`), preventing `wants_frame()`
    /// from ever wedging.
    fn retire_all_oneshots_unsampled(&mut self) {
        if !self.has_oneshots() {
            return;
        }
        let mut i = 0;
        while i < self.entries.len() {
            if !self.entries[i].is_ambient {
                self.remove_at(i);
            } else {
                i += 1;
            }
        }
        self.dirty = true;
        self.recompute_caches();
        self.debug_assert_invariants();
    }

    /// Hide looping emitters and clear `needs_initial` on an unsampled
    /// [`Phases::frame`] (`N2b`) so untimed hosts never wedge `wants_frame()`.
    fn hide_loops_unsampled(&mut self) {
        if self.ambient_count == 0 {
            return;
        }
        self.unsampled_hidden = true;
        for e in &mut self.entries {
            if e.is_ambient {
                e.needs_initial = false;
                e.next_due = None;
            }
        }
        self.recompute_caches();
    }

    /// Advance perceptual-step loop deadlines after a visible drawn frame.
    fn advance_loop_schedule(&mut self, sample_time: Option<Instant>, frame_drawn: bool) {
        if self.visible_ambient_count == 0 {
            return;
        }
        let Some(now) = sample_time else {
            return;
        };
        let due = self.any_loop_needs_initial || self.earliest_loop_due.is_some_and(|d| now >= d);
        if !frame_drawn && !due {
            return;
        }
        let mut earliest: Option<Instant> = None;
        for e in &mut self.entries {
            if e.is_ambient && !e.culled {
                e.needs_initial = false;
                let next = band_loop_next_wake_policy(e.loop_step, now);
                e.next_due = next;
                if let Some(d) = next {
                    earliest = Some(match earliest {
                        Some(cur) => cur.min(d),
                        None => d,
                    });
                }
            }
        }
        self.any_loop_needs_initial = false;
        self.earliest_loop_due = earliest;
    }
}

/// Frame flags passed to [`BandTable::publish`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct BandPublish {
    pub(crate) full: bool,
    pub(crate) occluded: bool,
    pub(crate) ambient_paused: bool,
    pub(crate) frame_drawing: bool,
}

impl BandTable {
    /// Publish overlay-band emitter changes into `delta`.
    ///
    /// Writes **zero** segments, records, or removals on intermediate ticks
    /// where the visible emitter set did not change (`!full && !dirty`).
    /// Returns `true` if anything was written into `delta`.
    pub(crate) fn publish(
        &mut self,
        ctx: BandPublish,
        sample_time: Option<Instant>,
        delta: &mut FrameDelta,
    ) -> bool {
        let BandPublish {
            full,
            occluded,
            ambient_paused,
            frame_drawing,
        } = ctx;
        let planned_ns = delta.target.host_ns;
        if planned_ns != 0 {
            self.stamp_pending(planned_ns);
            self.prune_expired(planned_ns);
        } else {
            // WFX1a R1: unsampled frame with no PresentTime retires finite
            // one-shots in this pass so wants_frame() never wedges.
            self.retire_all_oneshots_unsampled();
        }

        let unsampled = sample_time.is_none();
        if unsampled && !occluded {
            self.hide_loops_unsampled();
        } else if !unsampled && self.unsampled_hidden {
            self.unsampled_hidden = false;
        }

        let ambient_visible =
            !occluded && !unsampled && !ambient_paused && self.visible_ambient_count > 0;
        if !occluded && ambient_visible != self.published_ambient_visible {
            self.dirty = true;
        }

        let wrote = if !full && !self.dirty {
            false
        } else if let Some(seg_id) = self.segment_id {
            let visible_count = self.visible_count(ambient_visible);
            if visible_count > 0 {
                emit_band_segment(
                    delta,
                    seg_id,
                    &self.entries,
                    ambient_visible,
                    &mut self.emit_order,
                    &mut self.emit_recs,
                );
                self.published = true;
                self.published_ambient_visible = ambient_visible;
                self.dirty = false;
                true
            } else {
                let was_published = self.published;
                self.published = false;
                self.published_ambient_visible = false;
                self.dirty = false;
                if was_published && !full {
                    delta.remove_segment(seg_id);
                    true
                } else {
                    false
                }
            }
        } else {
            self.dirty = false;
            self.published = false;
            self.published_ambient_visible = false;
            false
        };

        if ambient_visible {
            self.advance_loop_schedule(
                sample_time,
                frame_drawing || wrote || self.has_shown_oneshots(),
            );
        }
        wrote
    }

    /// Replay currently published overlay-band emitters into `delta` (for
    /// [`Phases::replay`]).
    pub(crate) fn replay(&self, delta: &mut FrameDelta) {
        if !self.published {
            return;
        }
        let Some(seg_id) = self.segment_id else {
            return;
        };
        let include_ambient = self.published_ambient_visible;
        if self.visible_count(include_ambient) == 0 {
            return;
        }
        emit_band_segment_readonly(delta, seg_id, &self.entries, include_ambient);
    }

    const fn visible_count(&self, include_ambient: bool) -> usize {
        let oneshots = self.entries.len() - self.ambient_count - self.hidden_oneshots;
        if include_ambient {
            oneshots + self.visible_ambient_count
        } else {
            oneshots
        }
    }
}

/// Write the window-owned overlay-band emitter segment in deterministic play
/// (`seq`) order using pre-reserved scratch buffers (zero steady-frame heap
/// allocations, works cleanly past 64 looping entries).
#[cold]
#[inline(never)]
fn emit_band_segment(
    delta: &mut FrameDelta,
    seg_id: SegmentId,
    entries: &[BandEntry],
    include_ambient: bool,
    order: &mut Vec<(u64, u32)>,
    recs: &mut Vec<EmitterRec>,
) {
    order.clear();
    for (idx, e) in entries.iter().enumerate() {
        if !e.culled && (!e.is_ambient || include_ambient) {
            order.push((e.seq, idx as u32));
        }
    }
    if order.is_empty() {
        return;
    }
    order.sort_unstable_by_key(|&(seq, _)| seq);
    recs.clear();
    for &(_, idx) in order.iter() {
        recs.push(entries[idx as usize].rec);
    }
    let mut recorder = delta.begin_segment(SegmentHeader {
        id: seg_id,
        layer: Layer::Overlay,
        root_row: RowIndex::ZERO,
        order_key: u64::MAX,
        clip_group: 0,
    });
    recorder.push(recs);
    recorder.finish();
}

/// Replay path for `&BandTable`: uses stack buffers for `<= 64` visible
/// emitters (0 heap allocs on steady replay) and falls back to heap scratch
/// only when `> 64` looping emitters are simultaneously visible.
#[cold]
#[inline(never)]
fn emit_band_segment_readonly(
    delta: &mut FrameDelta,
    seg_id: SegmentId,
    entries: &[BandEntry],
    include_ambient: bool,
) {
    let mut count = 0usize;
    for e in entries {
        if !e.culled && (!e.is_ambient || include_ambient) {
            count += 1;
        }
    }
    if count == 0 {
        return;
    }
    if count <= MAX_WINDOW_EMITTERS {
        let mut order = [(0u64, 0u32); MAX_WINDOW_EMITTERS];
        let mut n = 0usize;
        for (idx, e) in entries.iter().enumerate() {
            if !e.culled && (!e.is_ambient || include_ambient) {
                order[n] = (e.seq, idx as u32);
                n += 1;
            }
        }
        order[..n].sort_unstable_by_key(|&(seq, _)| seq);
        let mut recs = [EmitterRec::default(); MAX_WINDOW_EMITTERS];
        for (out, &(_, idx)) in recs[..n].iter_mut().zip(&order[..n]) {
            *out = entries[idx as usize].rec;
        }
        let mut recorder = delta.begin_segment(SegmentHeader {
            id: seg_id,
            layer: Layer::Overlay,
            root_row: RowIndex::ZERO,
            order_key: u64::MAX,
            clip_group: 0,
        });
        recorder.push(&recs[..n]);
        recorder.finish();
        return;
    }
    let mut order = Vec::with_capacity(count);
    let mut recs = Vec::with_capacity(count);
    emit_band_segment(
        delta,
        seg_id,
        entries,
        include_ambient,
        &mut order,
        &mut recs,
    );
}

/// Overlay-band emitter handle obtained from [`crate::phase::Lease::band`] or
/// [`crate::phase::ActionCx::band`].
pub struct Band<'a> {
    phases: &'a mut Phases,
}

impl<'a> Band<'a> {
    pub(crate) const fn new(phases: &'a mut Phases) -> Self {
        Self { phases }
    }

    /// Play or restart an overlay-band emitter keyed by `(owner, slot)`.
    ///
    /// Returns `true` if accepted into the window's overlay band table, or
    /// `false` if refused (unmounted `owner`, invalid/zero-instance record,
    /// finite one-shot with `life_ms > MAX_ONESHOT_LIFE_MS`, finite one-shot
    /// under [`MotionMode::Off`] or while the window is occluded, or exceeding
    /// [`MAX_WINDOW_PARTICLES`]).
    ///
    /// Any caller-supplied `start_ns` on `rec` is ignored; `kui-core` stamps
    /// `start_time_ns` from `delta.target.host_ns` on the first frame that
    /// publishes the emitter. Looping emitters ([`EmitterRec::looping`]) are accepted
    /// with no 64-slot cap (capacity grows at registration only, never on a
    /// steady frame).
    ///
    /// Out-of-view culling of looping emitters (`N6`, review M1) follows
    /// `owner`'s layout rect only, tested against its clipping ancestors and
    /// the viewport. It ignores prop-row transforms (an owner slid in by an
    /// animated origin row while its layout rect is off-screen stays culled)
    /// and the emitter's reach (a ring wider than its owner disappears as
    /// soon as the owner's rect leaves the port).
    ///
    /// A finite one-shot on an owner hidden by an ancestor's Measure is
    /// refused unless a frame is already owed, for any reason, after whose
    /// layout the owner is checked again (F-622; show first, then play, to
    /// see it on show); one hidden
    /// after its first publish leaves the band and asks for no frame until
    /// shown, when it goes on at its own start.
    pub fn play(&mut self, owner: NodeId, slot: u8, rec: EmitterRec) -> bool {
        self.phases.band_play(owner, slot, rec)
    }

    /// Retire the emitter registered on `(owner, slot)`. Returns `true` if an
    /// active entry was removed.
    pub fn retire(&mut self, owner: NodeId, slot: u8) -> bool {
        self.phases.band_retire(owner, slot)
    }

    /// Retire every emitter owned by `owner`. Returns how many were removed.
    pub fn retire_owner(&mut self, owner: NodeId) -> usize {
        self.phases.band_retire_owner(owner)
    }

    /// Current occupancy and budget counters.
    #[must_use]
    pub fn stats(&self) -> BandStats {
        self.phases.band_stats()
    }

    /// The window-owned overlay-band [`SegmentId`], allocated lazily on the
    /// first accepted [`Self::play`].
    #[must_use]
    pub fn segment_id(&self) -> Option<SegmentId> {
        self.phases.band_segment_id()
    }
}

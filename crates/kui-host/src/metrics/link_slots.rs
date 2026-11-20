//! Link-slot accounting (KUI v2, `metrics`).
//!
//! A *slot* is one display refresh interval. Since V1 the grid is anchored on
//! the window's `FrameScheduler` slots: every produced frame calls
//! [`LinkSlotAccountant::anchor`] with its `FrameInfo` slot, start and period,
//! and instants between produces map to slots by extrapolating from the last
//! anchor. Before the first anchor, the grid starts at the first event.
//! Counters follow the 120 Hz frame budget's definitions:
//! - a slot is *demanded* while a frame is pending;
//! - it is *produced* when a frame starts production in it;
//! - it is *presented* when a frame produced in it reaches `Queue::present`;
//! - it is *missed* when it was demanded but not presented.
//!
//! A slot counts as demanded if demand was noted at any point during it.
//! ADR-047 defines a demand-active slot as one with demand at the slot's
//! start, so this accountant can count up to one extra miss per demand
//! onset: demand noted late in a slot, whose frame is produced just after
//! the boundary, marks the earlier slot demanded and unpresented.
//!
//! A present is attributed to its frame's produce slot, so slots stay open
//! [`SLOT_CLOSE_LAG`] slots after they end.
//!
//! The `slots_*` counters and `over_produced_frames` update only when a slot
//! closes, which happens [`SLOT_CLOSE_LAG`] slots after it ends. The `wakes`,
//! `frames_*` and `late_presents` counters update live, as each event is
//! noted. A live read therefore does not reconcile the two groups: the frames
//! of the open slots are counted, but their slots are not yet.

use std::time::{Duration, Instant};

use serde::Serialize;

/// Slots kept open after the current one, so that a present landing in a
/// later slot is still attributed to its frame's produce slot.
pub const SLOT_CLOSE_LAG: u64 = 2;

/// Grid period used when a caller supplies a period below kui-frame's
/// `MIN_PERIOD` (2.5 ms): kui-frame's 120 Hz default, so the accountant and
/// the scheduler share one floor and one fallback.
pub const DEFAULT_SLOT_PERIOD: Duration = kui_frame::vsync::DEFAULT_PERIOD;

const OPEN_SLOTS: usize = SLOT_CLOSE_LAG as usize + 1;

/// Cumulative link-slot counters for one window.
///
/// The `slots_*` counters (and `over_produced_frames`) move only when a slot
/// closes, [`SLOT_CLOSE_LAG`] slots after it ends. `wakes`, `frames_*` and
/// `late_presents` move live, so a live read does not reconcile the two.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LinkSlotCounters {
    /// Producer-loop wakes observed (live).
    pub wakes: u64,
    /// Slots fully accounted (closed).
    pub slots_closed: u64,
    /// Closed slots during which a frame was pending or produced at any
    /// point, not only at the slot's start (see the module docs).
    pub slots_demanded: u64,
    /// Closed slots in which at least one frame started production.
    pub slots_produced: u64,
    /// Closed slots with at least one frame that reached `Queue::present`.
    pub slots_presented: u64,
    /// Demanded closed slots with no presented frame (missed refreshes).
    pub slots_missed: u64,
    /// Demanded slots that needed no present: their demand was clean, or
    /// their frame's damage was empty (V1-D14).
    pub slots_clean_skipped: u64,
    /// Frames that started production (live).
    pub frames_produced: u64,
    /// Frames whose `Queue::present` returned (live).
    pub frames_presented: u64,
    /// Produced frames beyond the first in the same slot (over-production),
    /// counted when the slot closes. It includes overwritten frames that never
    /// reached `Queue::present`, so it is not a count of presents per slot.
    pub over_produced_frames: u64,
    /// Presents that arrived after their produce slot had closed (live).
    pub late_presents: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SlotState {
    index: u64,
    demanded: bool,
    clean_skipped: bool,
    unchanged: bool,
    produced: u32,
    presented: u32,
}

/// Pure link-slot state machine. Every method takes the instant it
/// accounts for.
#[derive(Clone, Debug)]
pub struct LinkSlotAccountant {
    period: Duration,
    anchor: Option<(Instant, u64)>,
    linked: bool,
    low: u64,
    current: u64,
    demand_active: bool,
    slots: [SlotState; OPEN_SLOTS],
    counters: LinkSlotCounters,
}

impl LinkSlotAccountant {
    /// An accountant with a `period` grid. A period below kui-frame's
    /// `MIN_PERIOD` (2.5 ms) falls back to [`DEFAULT_SLOT_PERIOD`].
    pub fn new(period: Duration) -> Self {
        Self {
            period: sanitize_period(period),
            anchor: None,
            linked: false,
            low: 0,
            current: 0,
            demand_active: false,
            slots: [SlotState::default(); OPEN_SLOTS],
            counters: LinkSlotCounters::default(),
        }
    }

    /// The current grid period.
    pub const fn period(&self) -> Duration {
        self.period
    }

    /// The slot containing `at`. The first call anchors slot 0 at `at`.
    fn slot_of(&mut self, at: Instant) -> u64 {
        let (anchor_at, anchor_index) = *self.anchor.get_or_insert((at, self.current));
        let elapsed = at.saturating_duration_since(anchor_at).as_nanos();
        let slots = u64::try_from(elapsed / self.period.as_nanos()).unwrap_or(u64::MAX);
        anchor_index.saturating_add(slots)
    }

    /// The window's frame loop woke.
    pub fn note_wake(&mut self, at: Instant) {
        self.advance_at(at);
        self.counters.wakes += 1;
    }

    /// Whether demand is pending at `at`: the window task's demand notes,
    /// `false` when its loop waits with none noted or the window is occluded.
    pub fn note_demand(&mut self, at: Instant, active: bool) {
        let index = self.advance_at(at);
        self.demand_active = active;
        if active && let Some(slot) = self.open_slot(index) {
            slot.demanded = true;
        }
    }

    /// The clean-frame gate skipped a demanded wake at `at`.
    pub fn note_clean_skip(&mut self, at: Instant) {
        let index = self.advance_at(at);
        self.demand_active = false;
        if let Some(slot) = self.open_slot(index) {
            slot.demanded = true;
            slot.clean_skipped = true;
        }
    }

    /// Whether a scheduler slot anchored the grid (tests).
    #[cfg(test)]
    pub(crate) const fn linked(&self) -> bool {
        self.linked
    }

    /// A frame started production at `at`. Returns its produce slot.
    pub fn note_produced(&mut self, at: Instant) -> u64 {
        let index = self.advance_at(at);
        self.demand_active = false;
        self.counters.frames_produced += 1;
        if let Some(slot) = self.open_slot(index) {
            slot.demanded = true;
            slot.produced = slot.produced.saturating_add(1);
        }
        index
    }

    /// The frame produced in `produce_slot` reached `Queue::present` at `at`.
    pub fn note_presented(&mut self, produce_slot: u64, at: Instant) {
        self.advance_at(at);
        self.counters.frames_presented += 1;
        match self.open_slot(produce_slot) {
            Some(slot) => slot.presented = slot.presented.saturating_add(1),
            None => self.counters.late_presents += 1,
        }
    }

    /// The frame produced in `produce_slot` retired with empty damage at
    /// `at`: the screen already showed its content, so the slot is current
    /// without a present (V1-D14). It counts as clean, not missed.
    pub fn note_unchanged(&mut self, produce_slot: u64, at: Instant) {
        self.advance_at(at);
        if let Some(slot) = self.open_slot(produce_slot) {
            slot.unchanged = true;
        }
    }

    /// Anchor the grid on a scheduler slot: `slot` began at `begin` and lasts
    /// `period` (KUI v2 V1). Later instants map to slots by extrapolating from
    /// this anchor until the next one.
    ///
    /// The scheduler's numbering wins. The first anchor, and any anchor behind
    /// the open window (the scheduler renumbered), close every open slot and
    /// restart the window at `slot`, so a renumbering never counts the index
    /// gap as closed or missed slots.
    pub fn anchor(&mut self, slot: kui_frame::SlotIndex, begin: Instant, period: Duration) {
        let index = slot.0;
        if !self.linked || index < self.low {
            if self.anchor.is_some() {
                for closing in self.low..=self.current {
                    self.close(closing);
                }
            }
            self.low = index;
            self.current = index;
            self.slots[slot_position(index)] = SlotState {
                index,
                demanded: self.demand_active,
                ..SlotState::default()
            };
            self.linked = true;
        } else {
            self.advance_to(index);
        }
        self.period = sanitize_period(period);
        self.anchor = Some((begin, index));
    }

    /// A display-link tick at `timestamp` began a refresh of `period` (V1-D21).
    ///
    /// Between produces, the grid re-phases on the link's own ticks instead
    /// of extrapolating from the last [`Self::anchor`]. The scheduler's
    /// numbering is kept: before the first anchor a tick does nothing, and a
    /// tick in the second half of an extrapolated slot starts the next one,
    /// so tick jitter opens exactly one slot per tick. A tick half a slot or
    /// more before the anchor reports an earlier slot (a late callback whose
    /// slot a produce already anchored past): it changes nothing.
    pub fn note_link_tick(&mut self, timestamp: Instant, period: Duration) {
        if !self.linked {
            return;
        }
        let Some((anchor_at, _)) = self.anchor else {
            return;
        };
        if anchor_at.saturating_duration_since(timestamp).as_nanos() * 2 >= self.period.as_nanos() {
            return;
        }
        let grid_index = self.slot_of(timestamp);
        let slot_ns = self.period.as_nanos();
        let offset = timestamp.saturating_duration_since(anchor_at).as_nanos() % slot_ns;
        let index = if offset * 2 >= slot_ns {
            grid_index + 1
        } else {
            grid_index
        };
        self.advance_to(index);
        self.period = sanitize_period(period);
        self.anchor = Some((timestamp, index));
    }

    /// Close every slot that ended at least [`SLOT_CLOSE_LAG`] slots before
    /// `now`, and return the counters.
    pub fn counters_at(&mut self, now: Instant) -> LinkSlotCounters {
        self.advance_at(now);
        self.counters
    }

    fn advance_at(&mut self, at: Instant) -> u64 {
        let index = self.slot_of(at);
        self.advance_to(index);
        index
    }

    fn open_slot(&mut self, index: u64) -> Option<&mut SlotState> {
        if index < self.low || index > self.current {
            return None;
        }
        let slot = &mut self.slots[slot_position(index)];
        debug_assert_eq!(slot.index, index, "open-slot ring out of step");
        Some(slot)
    }

    fn advance_to(&mut self, index: u64) {
        if index <= self.current {
            return;
        }
        let new_low = index.saturating_sub(SLOT_CLOSE_LAG);
        let close_end = new_low.min(self.current + 1);
        for closing in self.low..close_end {
            self.close(closing);
        }
        if new_low > self.current + 1 {
            // Slots that were never opened: close them in O(1).
            let skipped = new_low - (self.current + 1);
            self.counters.slots_closed += skipped;
            if self.demand_active {
                self.counters.slots_demanded += skipped;
                self.counters.slots_missed += skipped;
            }
        }
        for opening in (self.current + 1).max(new_low)..=index {
            self.slots[slot_position(opening)] = SlotState {
                index: opening,
                demanded: self.demand_active,
                ..SlotState::default()
            };
        }
        self.low = self.low.max(new_low);
        self.current = index;
    }

    fn close(&mut self, index: u64) {
        let slot = self.slots[slot_position(index)];
        debug_assert_eq!(slot.index, index, "closing a slot the ring no longer holds");
        let counters = &mut self.counters;
        counters.slots_closed += 1;
        if slot.produced > 0 {
            counters.slots_produced += 1;
            counters.over_produced_frames += u64::from(slot.produced - 1);
        }
        if slot.presented > 0 {
            counters.slots_presented += 1;
        }
        if slot.demanded {
            counters.slots_demanded += 1;
            if slot.presented == 0 {
                if (slot.produced == 0 && slot.clean_skipped) || slot.unchanged {
                    counters.slots_clean_skipped += 1;
                } else {
                    counters.slots_missed += 1;
                }
            }
        }
    }
}

const fn slot_position(index: u64) -> usize {
    (index % OPEN_SLOTS as u64) as usize
}

/// The scheduler's own clamp, so the two grids can never differ in period.
const fn sanitize_period(period: Duration) -> Duration {
    kui_frame::vsync::sanitize_period(period)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: Duration = Duration::from_millis(10);

    fn after(base: Instant, micros: u64) -> Instant {
        base + Duration::from_micros(micros)
    }

    /// One frame of a continuously animating producer: wake and produce at
    /// `at`, re-arm demand 0.1 ms later, present 1 ms later.
    fn animate_frame(accountant: &mut LinkSlotAccountant, at: Instant) {
        accountant.note_wake(at);
        accountant.note_demand(at, true);
        let slot = accountant.note_produced(at);
        accountant.note_demand(at + Duration::from_micros(100), true);
        accountant.note_presented(slot, at + Duration::from_millis(1));
    }

    #[test]
    fn steady_one_frame_per_slot_misses_nothing() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        for frame in 0..10 {
            animate_frame(&mut accountant, after(base, frame * 10_000));
        }
        assert_eq!(
            accountant.counters_at(after(base, 120_000)),
            LinkSlotCounters {
                wakes: 10,
                slots_closed: 10,
                slots_demanded: 10,
                slots_produced: 10,
                slots_presented: 10,
                slots_missed: 0,
                slots_clean_skipped: 0,
                frames_produced: 10,
                frames_presented: 10,
                over_produced_frames: 0,
                late_presents: 0,
            }
        );
    }

    #[test]
    fn producing_slower_than_the_period_misses_the_skipped_slot() {
        // Period 10 ms, production every 12 ms (the 97.2 fps shape): frames
        // land in slots 0, 1, 2, 3, 4, 6. Slot 5 was demanded throughout
        // and never presented.
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        for frame in 0..6 {
            animate_frame(&mut accountant, after(base, frame * 12_000));
        }
        assert_eq!(
            accountant.counters_at(after(base, 85_000)),
            LinkSlotCounters {
                wakes: 6,
                slots_closed: 6,
                slots_demanded: 6,
                slots_produced: 5,
                slots_presented: 5,
                slots_missed: 1,
                slots_clean_skipped: 0,
                frames_produced: 6,
                frames_presented: 6,
                over_produced_frames: 0,
                late_presents: 0,
            }
        );
    }

    #[test]
    fn a_clean_gate_skip_is_not_a_missed_slot() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.note_wake(base);
        accountant.note_demand(base, true);
        accountant.note_clean_skip(after(base, 1_000));
        let counters = accountant.counters_at(after(base, 35_000));
        assert_eq!(counters.slots_closed, 1);
        assert_eq!(counters.slots_demanded, 1);
        assert_eq!(counters.slots_clean_skipped, 1);
        assert_eq!(counters.slots_missed, 0);
    }

    #[test]
    fn over_production_and_unpresented_frames_are_counted() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        assert_eq!(accountant.note_produced(base), 0);
        let second = accountant.note_produced(after(base, 2_000));
        assert_eq!(second, 0);
        accountant.note_presented(second, after(base, 3_000));
        assert_eq!(accountant.note_produced(after(base, 15_000)), 1);
        assert_eq!(
            accountant.counters_at(after(base, 45_000)),
            LinkSlotCounters {
                wakes: 0,
                slots_closed: 2,
                slots_demanded: 2,
                slots_produced: 2,
                slots_presented: 1,
                slots_missed: 1,
                slots_clean_skipped: 0,
                frames_produced: 3,
                frames_presented: 1,
                over_produced_frames: 1,
                late_presents: 0,
            }
        );
    }

    #[test]
    fn a_present_after_its_slot_closed_is_late_and_the_slot_missed() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        let slot = accountant.note_produced(base);
        accountant.note_presented(slot, after(base, 35_000));
        let counters = accountant.counters_at(after(base, 35_000));
        assert_eq!(counters.slots_missed, 1);
        assert_eq!(counters.late_presents, 1);
        assert_eq!(counters.frames_presented, 1);
        assert_eq!(counters.slots_presented, 0);
    }

    #[test]
    fn an_idle_gap_closes_in_constant_time_without_demand() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.note_wake(base);
        let counters = accountant.counters_at(base + PERIOD * 1_000_000);
        assert_eq!(counters.slots_closed, 999_998);
        assert_eq!(counters.slots_demanded, 0);
        assert_eq!(counters.slots_missed, 0);
        assert_eq!(counters.wakes, 1);
    }

    #[test]
    fn a_park_with_pending_demand_misses_every_parked_slot() {
        // The HOST-15 shape: demand stays active while the loop is parked.
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.note_wake(base);
        accountant.note_demand(base, true);
        let counters = accountant.counters_at(base + PERIOD * 1_000);
        assert_eq!(counters.slots_closed, 998);
        assert_eq!(counters.slots_demanded, 998);
        assert_eq!(counters.slots_missed, 998);
    }

    #[test]
    fn anchoring_on_a_scheduler_slot_adopts_its_index() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.note_wake(base);
        accountant.anchor(kui_frame::SlotIndex(40), after(base, 3_000), PERIOD);
        assert_eq!(accountant.note_produced(after(base, 3_500)), 40);
        assert_eq!(
            accountant.note_produced(after(base, 13_500)),
            41,
            "extrapolates one period past the anchor"
        );
    }

    #[test]
    fn a_renumbering_anchor_does_not_count_the_index_gap() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.note_wake(base);
        accountant.anchor(kui_frame::SlotIndex(1_000), after(base, 1_000), PERIOD);
        let counters = accountant.counters_at(after(base, 1_000));
        assert_eq!(counters.slots_closed, 1, "only the pre-anchor slot closes");
        assert_eq!(counters.slots_missed, 0);
    }

    #[test]
    fn an_anchor_carries_the_scheduler_period() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.anchor(kui_frame::SlotIndex(5), base, Duration::from_millis(5));
        assert_eq!(accountant.period(), Duration::from_millis(5));
        assert_eq!(accountant.note_produced(after(base, 11_000)), 7);
    }

    #[test]
    fn a_demanded_slot_between_anchors_is_missed() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.anchor(kui_frame::SlotIndex(10), base, PERIOD);
        accountant.note_demand(base, true);
        let produced = accountant.note_produced(base);
        accountant.note_presented(produced, after(base, 1_000));
        accountant.note_demand(after(base, 2_000), true);
        accountant.anchor(kui_frame::SlotIndex(12), after(base, 20_000), PERIOD);
        let counters = accountant.counters_at(after(base, 50_000));
        assert_eq!(
            counters.slots_missed, 2,
            "slots 11 and 12 were demanded and not presented"
        );
    }

    #[test]
    fn a_zero_period_falls_back_to_120_hz() {
        assert_eq!(
            LinkSlotAccountant::new(Duration::ZERO).period(),
            DEFAULT_SLOT_PERIOD
        );
    }

    #[test]
    fn an_empty_damage_frame_leaves_its_slot_current_not_missed() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.note_wake(base);
        accountant.note_demand(base, true);
        let slot = accountant.note_produced(after(base, 500));
        accountant.note_unchanged(slot, after(base, 2_000));
        let counters = accountant.counters_at(after(base, 35_000));
        assert_eq!(counters.slots_demanded, 1);
        assert_eq!(
            counters.slots_missed, 0,
            "V1-D14: nothing changed on screen, so no refresh was missed"
        );
        assert_eq!(counters.slots_clean_skipped, 1);
        assert_eq!(counters.frames_presented, 0);
    }

    #[test]
    fn a_link_tick_before_the_first_scheduler_anchor_is_ignored() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.note_link_tick(after(base, 7_000), Duration::from_millis(5));
        assert_eq!(accountant.period(), PERIOD, "no scheduler numbering yet");
    }

    /// The loop notes a wake before any tick, and a wake alone starts the
    /// accountant's own grid. That grid has no scheduler numbering either.
    #[test]
    fn a_link_tick_after_a_wake_but_before_the_first_anchor_is_ignored() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.note_wake(base);
        accountant.note_link_tick(after(base, 7_000), Duration::from_millis(5));
        assert_eq!(
            accountant.period(),
            PERIOD,
            "the tick's period is not taken"
        );
        assert_eq!(
            accountant.note_produced(after(base, 8_000)),
            0,
            "and the tick opened no slot"
        );
    }

    #[test]
    fn a_link_tick_rephases_the_grid_and_keeps_the_scheduler_numbering() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.anchor(kui_frame::SlotIndex(40), base, PERIOD);
        // The link's phase is 7 ms into slot 40: past half a slot, so the
        // tick opens slot 41.
        accountant.note_link_tick(after(base, 7_000), PERIOD);
        assert_eq!(accountant.note_produced(after(base, 8_000)), 41);
        accountant.note_link_tick(after(base, 17_000), PERIOD);
        assert_eq!(accountant.note_produced(after(base, 18_000)), 42);
    }

    #[test]
    fn a_jittered_tick_opens_exactly_one_slot() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.anchor(kui_frame::SlotIndex(0), base, PERIOD);
        for (expected, tick_us) in [(0_u64, 0_u64), (1, 10_300), (2, 19_800), (3, 30_100)] {
            accountant.note_link_tick(after(base, tick_us), PERIOD);
            assert_eq!(
                accountant.note_produced(after(base, tick_us + 100)),
                expected
            );
        }
    }

    /// A tick for an earlier slot than the anchor's (here V(4) after slot 5
    /// was anchored), which a starved CoreVideo callback can deliver, would
    /// saturate to the anchor's index and move the grid a slot ahead: slot
    /// 6's frame would count in slot 7, slot 7's as a second frame there,
    /// and slot 8, opened by demand on the moved grid, would close missed.
    #[test]
    fn a_tick_older_than_the_anchor_keeps_the_numbering() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.anchor(kui_frame::SlotIndex(5), base, PERIOD);
        accountant.note_demand(base, true);
        let produced = accountant.note_produced(base);
        accountant.note_presented(produced, after(base, 1_000));
        accountant.note_link_tick(base - PERIOD, PERIOD);
        accountant.note_demand(after(base, 10_000), true);
        assert_eq!(accountant.note_produced(after(base, 10_100)), 6);
        accountant.note_presented(6, after(base, 11_000));
        accountant.note_demand(after(base, 20_000), true);
        accountant.anchor(kui_frame::SlotIndex(7), after(base, 20_000), PERIOD);
        let produced = accountant.note_produced(after(base, 20_100));
        assert_eq!(produced, 7);
        accountant.note_presented(produced, after(base, 21_000));
        let counters = accountant.counters_at(after(base, 60_000));
        assert_eq!(
            (counters.slots_missed, counters.over_produced_frames),
            (0, 0),
            "{counters:?}"
        );
    }

    /// The bound is half a slot: a tick 0.4 of a slot before the anchor is
    /// jitter on the anchor's own vsync and re-phases the grid; one half a
    /// slot or more before it (0.5, 0.6) reports the slot before and changes
    /// nothing.
    #[test]
    fn only_a_tick_half_a_slot_before_the_anchor_is_ignored() {
        let base = Instant::now();
        for (before_us, slot) in [(4_000, 6), (5_000, 5), (6_000, 5)] {
            let mut accountant = LinkSlotAccountant::new(PERIOD);
            accountant.anchor(kui_frame::SlotIndex(5), base, PERIOD);
            accountant.note_link_tick(base - Duration::from_micros(before_us), PERIOD);
            assert_eq!(
                accountant.note_produced(after(base, 6_100)),
                slot,
                "a tick {before_us} us before the anchor"
            );
        }
    }

    #[test]
    fn the_tick_period_replaces_the_grid_period() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.anchor(kui_frame::SlotIndex(0), base, PERIOD);
        accountant.note_link_tick(after(base, 10_000), Duration::from_micros(8_333));
        assert_eq!(accountant.period(), Duration::from_micros(8_333));
    }

    /// The scheduler clamps such a period to its default, so the accountant
    /// must not count thousands of slots a millisecond against it.
    #[test]
    fn a_tick_period_below_the_schedulers_floor_falls_back_to_the_default() {
        let base = Instant::now();
        let mut accountant = LinkSlotAccountant::new(PERIOD);
        accountant.anchor(kui_frame::SlotIndex(0), base, PERIOD);
        accountant.note_link_tick(after(base, 10_000), Duration::from_micros(999));
        assert_eq!(accountant.period(), DEFAULT_SLOT_PERIOD);
        assert_eq!(
            LinkSlotAccountant::new(Duration::from_nanos(1)).period(),
            DEFAULT_SLOT_PERIOD
        );
    }
}

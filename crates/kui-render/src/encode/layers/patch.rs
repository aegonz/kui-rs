//! The patched cut (F-771 step 4a): a structural update that changes the
//! last cut only in the store's windows, instead of cutting the whole
//! painter list again.
//!
//! A window is a segment whose kept runs changed row or kind, with as many
//! runs as before (a press: a key's runs move onto its press row and back),
//! so no painter index moves. Adjacent windows are one span. A span is
//! patched when, against the last cut:
//!
//! - every run in it lies in a group it opened (a *window group*), never
//!   directly in a group open across its start (an *ancestor*), in the last
//!   cut and in this one;
//! - its *top* groups (the window groups whose parent is an ancestor) are
//!   the last cut's, one for one, by key, container and parent: each
//!   ancestor's entries keep their count and identities;
//! - the groups open after it are the last cut's ("resync"): the stacks
//!   left at its end, cut to the next run's container chain, are the same
//!   groups, none opened in the window (the next run is then grouped as in
//!   the last cut, and so is everything after it);
//! - no effect barrier is in it, and its first run is not an epoch's first.
//!
//! Window groups are opened and closed inside their span, so they are one
//! stretch of groups (G) and their entries one stretch of entries (E). The
//! patch replaces each span's stretches with its new groups and entries,
//! moves the indices between spans whose shift is not 0 (memmove-class, in
//! place) and fixes the indices that point at moved groups or entries:
//! O(window + the groups between two windows whose shifts do not cancel),
//! not O(painter list). The window groups are layered as on a cut, against
//! the last cut's (the stash, F-764 A1/A2's carry and keep); everything
//! else is visited as an incremental update visits it, from the seeds: the
//! reshaped runs, the dirty rows, the changed container entries and the
//! window groups' new entry footprints and profiles, settled into their
//! ancestors.
//!
//! Anything else falls back to the whole cut, counted by reason
//! ([`CutFallback`]): a window whose run count changed (hover's, step 4b),
//! a straddle or an opener (step 4b), an ancestor splice, a barrier, more
//! than [`MAX_WINDOWS`] windows, a bound, a capacity.

use super::{
    BARRIER, Bounds, BoundsTree, CANDIDATE, EMPTY, GROUP, Group, LayerReport, Layering, MAX_DEPTH,
    NO_BOT, NO_CONTAINER, NO_ENTRY, NO_GROUP, NO_ROW, NO_TOP, PRun, ROOT, RunInfo, S, Window, bit,
    bounds_tree, chain_slot, group_key, run_id, set_bit, take_last,
};

/// The most windows a cut patches (design section 3.1's K); past it, a
/// cut.
const MAX_WINDOWS: usize = 16;

/// In the plan's stack and pairs: a group the span opens, by its place
/// among the span's new groups, beside an old group's index (below it).
const LOCAL: u32 = 1 << 30;

/// Why a structural update cut the painter list again instead of patching
/// the last cut in the store's windows (F-771 step 4a).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CutFallback {
    /// The layering's first cut, or a reset.
    Reset,
    /// The store walked or sorted its painter list: no windows.
    Walked,
    /// A row's container, or a container's parent, changed.
    Regroup,
    /// A window's run count changed (F-771 step 4b).
    Count,
    /// More windows than a cut patches.
    Windows,
    /// The windows hold more than an eighth of the painter list.
    Bound,
    /// An effect barrier in a window, in the last cut or this one.
    Barrier,
    /// A window's run lies directly in a group open across the window's
    /// start, or the window's top groups are not the last cut's.
    Ancestor,
    /// The groups open after a window are not the last cut's.
    Straddle,
    /// A window opens a group still open after it, or its epoch's root.
    Opener,
    /// The store's list of vacated footprints or of reshaped runs
    /// overflowed, or the footprints a patch checks are too many.
    Vacated,
    /// An array the patch grows has no room left: the cut reserves it.
    Capacity,
}

impl CutFallback {
    /// Every reason, in [`CutFallbacks`]' order.
    pub const ALL: [Self; 12] = [
        Self::Reset,
        Self::Walked,
        Self::Regroup,
        Self::Count,
        Self::Windows,
        Self::Bound,
        Self::Barrier,
        Self::Ancestor,
        Self::Straddle,
        Self::Opener,
        Self::Vacated,
        Self::Capacity,
    ];

    const fn index(self) -> usize {
        self as usize
    }
}

/// Structural updates that cut the painter list again, by [`CutFallback`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CutFallbacks([u64; CutFallback::ALL.len()]);

impl CutFallbacks {
    /// The cuts for `why`.
    #[must_use]
    pub const fn get(&self, why: CutFallback) -> u64 {
        self.0[why.index()]
    }

    /// The cuts for any reason.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.0.iter().sum()
    }

    /// Count one cut for `why`.
    pub(crate) const fn note(&mut self, why: CutFallback) {
        self.0[why.index()] += 1;
    }
}

/// One span of adjacent windows, as the plan found it.
#[derive(Debug, Clone, Copy, Default)]
struct Span {
    /// Its painter entries.
    s: u32,
    r: u32,
    /// The last cut's groups it opened, and their entries.
    og0: u32,
    og1: u32,
    oe0: u32,
    oe1: u32,
    /// Its new groups in [`Patch::groups`], its pairs in [`Patch::pairs`]
    /// and its old top groups in [`Patch::tops`].
    g_lo: u32,
    g_hi: u32,
    p_lo: u32,
    p_hi: u32,
    t_lo: u32,
    t_hi: u32,
    /// Its epoch: the barriers before it.
    epoch: u32,
}

/// One splice of an index space: `old` elements at `at` replaced by `new`.
#[derive(Debug, Clone, Copy)]
struct Splice {
    at: u32,
    old: u32,
    new: u32,
}

/// Groups between two spans (new indices) whose index or entries moved.
#[derive(Debug, Clone, Copy)]
struct Stretch {
    from: u32,
    to: u32,
    de: i64,
}

/// A patched cut's scratch, kept between frames so a steady patch
/// allocates nothing.
#[derive(Debug, Default)]
pub(in crate::encode) struct Patch {
    spans: Vec<Span>,
    /// Every span's new groups, in cut order. A span's top groups' parents
    /// are old group indices (ancestors); the others' are [`LOCAL`] places.
    groups: Vec<Group>,
    /// Per new group: [`CANDIDATE`] when its opening run kept its place and
    /// group, else [`NO_GROUP`]; whether its runs are clean; whether it has
    /// a child group.
    carry: Vec<u32>,
    clean: Vec<bool>,
    has_child: Vec<bool>,
    /// Each span's (parent, entry) pairs into its new groups, in painter
    /// order: the parent a [`LOCAL`] place, the entry a run or
    /// [`GROUP`] | a local place; and their identities.
    pairs: Vec<(u32, u32)>,
    pair_ids: Vec<u64>,
    /// Each span's old top groups, with their entries' places.
    tops: Vec<(u32, u32)>,
    stack: Vec<u32>,
    start: Vec<u32>,
    end: Vec<u32>,
    chain: Vec<u32>,
    segs: Vec<u32>,
    counts: Vec<u32>,
    /// The keys clean window runs left, and the footprints they vacated
    /// through the rows alone.
    left: Vec<u64>,
    departed: Vec<(u32, Bounds)>,
    g_splices: Vec<Splice>,
    e_splices: Vec<Splice>,
    stretches: Vec<Stretch>,
    /// The groups the sweep fixed ([`LayerReport::moved`]).
    moved: u32,
    /// The groups and entries after the patch, and the stashed old groups.
    new_g: usize,
    new_e: usize,
    stash: usize,
    /// The most groups and entries the patches may reach until the next
    /// cut ([`Layering::headroom`]): past them a patch falls back on
    /// [`CutFallback::Capacity`], at a count the cut set, whatever the
    /// lists' capacities grew to.
    room_g: usize,
    room_e: usize,
}

impl Patch {
    fn reset(&mut self) {
        self.moved = 0;
        self.spans.clear();
        self.groups.clear();
        self.carry.clear();
        self.clean.clear();
        self.has_child.clear();
        self.pairs.clear();
        self.pair_ids.clear();
        self.tops.clear();
        self.left.clear();
        self.departed.clear();
    }

    /// An old group's new index; `None` for a group a span replaced.
    fn map_g(&self, old: u32) -> Option<u32> {
        map(&self.g_splices, old)
    }

    /// An old entry's new position; `None` for an entry a span replaced.
    fn map_e(&self, old: u32) -> Option<u32> {
        map(&self.e_splices, old)
    }

    /// Whether new group `g` lies in a stretch the sweep fixes.
    fn swept(&self, g: u32) -> bool {
        self.stretches
            .iter()
            .any(|stretch| (stretch.from..stretch.to).contains(&g))
    }
}

/// An old index's new one through `splices` (in order, apart).
fn map(splices: &[Splice], old: u32) -> Option<u32> {
    let mut shift = 0i64;
    for splice in splices {
        if old < splice.at {
            break;
        }
        if old < splice.at + splice.old {
            return None;
        }
        shift += i64::from(splice.new) - i64::from(splice.old);
    }
    Some((i64::from(old) + shift) as u32)
}

/// Move the stretches between `splices` (in order, apart) of a list of
/// `len` elements in place, each by the shift the splices before it make:
/// `shift(from, to, by)` moves `from..to` to `from + by`. Downward stretches
/// front to back, then the tail, then upward stretches back to front, so no
/// stretch is written over before it moves (as `splice_layers` moves the
/// layers). A splice's own elements are not moved: its new ones are
/// written after.
fn move_stretches(splices: &[Splice], len: usize, mut shift: impl FnMut(usize, usize, isize)) {
    let delta = |splice: &Splice| splice.new as isize - splice.old as isize;
    let (mut from, mut by) = (0usize, 0isize);
    for splice in splices {
        let to = splice.at as usize;
        if by < 0 && to > from {
            shift(from, to, by);
        }
        from = (splice.at + splice.old) as usize;
        by += delta(splice);
    }
    if by != 0 && len > from {
        shift(from, len, by);
    }
    for (at, splice) in splices.iter().enumerate().rev() {
        by -= delta(splice);
        let from = at.checked_sub(1).map_or(0, |before| {
            (splices[before].at + splices[before].old) as usize
        });
        let to = splice.at as usize;
        if by > 0 && to > from {
            shift(from, to, by);
        }
    }
}

/// [`move_stretches`]' move for elements that are not `Copy`: by swaps, so
/// what a stretch lands on goes where it was (the trees' buffers are kept).
fn swap_stretch<T>(list: &mut [T], from: usize, to: usize, by: isize) {
    if by > 0 {
        for at in (from..to).rev() {
            list.swap(at, at + by as usize);
        }
    } else {
        for at in from..to {
            list.swap(at, at - by.unsigned_abs());
        }
    }
}

/// `list`'s capacity holds `len` elements.
const fn holds<T>(list: &Vec<T>, len: usize) -> bool {
    list.capacity() >= len
}

/// The room the patches get past a cut's `len`: an eighth more, at least
/// 64.
const fn room(len: usize) -> usize {
    len + len / 8 + 64
}

/// Reserve `list` to hold [`room`] of `len` elements, growing as a `Vec`
/// does (amortized: a list that grows a little each cut is not copied
/// each cut). The fallback for a capacity reads the cut's budget
/// ([`Patch::room_g`]), not the capacities.
fn reserve_room<T>(list: &mut Vec<T>, len: usize) {
    let room = room(len);
    if list.capacity() < room {
        list.reserve(room - list.len());
    }
}

const BLANK: Group = Group {
    container: ROOT,
    parent: NO_GROUP,
    key: 0,
    first: 0,
    end: 0,
    at: 0,
    top: [NO_TOP; S],
    bot: [NO_BOT; S],
    foot: EMPTY,
    base: 0,
    epoch: 0,
    profile_at: 0,
};

impl Layering {
    /// Room, at a cut of `groups` groups and `entries` entries, for the
    /// patched cuts until the next cut to grow them without allocating.
    pub(super) fn headroom(&mut self, groups: usize, entries: usize) {
        self.patch.room_g = room(groups);
        self.patch.room_e = room(entries);
        let words = |n: usize| n.div_ceil(64) + 1;
        reserve_room(&mut self.groups, groups);
        reserve_room(&mut self.trees, groups);
        reserve_room(&mut self.seed_count, groups);
        reserve_room(&mut self.touched_at, groups);
        reserve_room(&mut self.whole, groups);
        reserve_room(&mut self.carry, groups);
        reserve_room(&mut self.clean, groups);
        reserve_room(&mut self.chain_next, groups);
        reserve_room(&mut self.chain_prev, groups);
        // The chain's slots: up to one a group when the first incremental
        // update after the cut chains them, and the slots the patches open
        // after it (the keys' presses fell back every other frame without).
        reserve_room(&mut self.chain_used, groups);
        reserve_room(&mut self.work, words(groups));
        reserve_room(&mut self.rebase, words(groups));
        reserve_room(&mut self.keep, words(groups));
        reserve_room(&mut self.parents, words(groups));
        reserve_room(&mut self.entries, entries);
        reserve_room(&mut self.off, entries);
        reserve_room(&mut self.ids, entries);
        reserve_room(&mut self.prev, entries);
        reserve_room(&mut self.touched, entries);
        reserve_room(&mut self.cands, entries);
        reserve_room(&mut self.marks, words(entries));
        reserve_room(&mut self.seeds, words(entries));
    }

    /// Patch the last cut in the store's windows (the module's doc), and
    /// layer it; or say why not, having changed nothing.
    #[inline(never)]
    pub(super) fn patch_cut(
        &mut self,
        painter: &[PRun],
        runs: &mut [RunInfo],
        vacated: Option<&[(u32, Bounds)]>,
        reshaped: Option<&[(u32, u32)]>,
        windows: Option<&[Window]>,
        report: &mut LayerReport,
    ) -> Result<(), CutFallback> {
        if self.containers.regroup {
            return Err(CutFallback::Regroup);
        }
        let Some(windows) = windows.filter(|windows| !windows.is_empty()) else {
            return Err(CutFallback::Walked);
        };
        let (Some(vacated), Some(reshaped)) = (vacated, reshaped) else {
            return Err(CutFallback::Vacated);
        };
        let mut patch = std::mem::take(&mut self.patch);
        let planned = self.plan(&mut patch, painter, runs, windows, vacated.len());
        if planned.is_ok() {
            self.link_rows(painter.len());
            self.link_chains();
            self.apply(&mut patch, painter, runs);
        }
        self.patch = patch;
        planned?;
        self.visit_patched(painter, runs, vacated, reshaped, report);
        Ok(())
    }

    /// The patch, read from the last cut and the painter list, into
    /// `patch`; nothing else is written.
    fn plan(
        &self,
        patch: &mut Patch,
        painter: &[PRun],
        runs: &[RunInfo],
        windows: &[Window],
        vacated: usize,
    ) -> Result<(), CutFallback> {
        patch.reset();
        if windows.len() > MAX_WINDOWS {
            return Err(CutFallback::Windows);
        }
        let len = painter.len();
        if len != self.group_of.len() || len != self.layer.len() {
            // A window whose run count changed (step 4b's) changes the
            // list's length too: counted as that, not as a walk.
            let counted = windows.iter().any(|window| {
                window.old_len != window.new_len || window.old_start != window.new_start
            });
            return Err(if counted {
                CutFallback::Count
            } else {
                CutFallback::Walked
            });
        }
        let mut held = 0usize;
        for window in windows {
            if window.old_len != window.new_len || window.old_start != window.new_start {
                return Err(CutFallback::Count);
            }
            if window.new_len == 0 {
                continue;
            }
            let (s, r) = (window.new_start, window.new_start + window.new_len);
            held += window.new_len as usize;
            match patch.spans.last_mut() {
                // The store's windows are in painter's order, apart: an
                // overlap is the store's bug (a walk in release builds).
                Some(last) if last.r > s => {
                    debug_assert!(false, "the store's windows overlap");
                    return Err(CutFallback::Walked);
                }
                Some(last) if last.r == s => last.r = r,
                _ => patch.spans.push(Span {
                    s,
                    r,
                    ..Span::default()
                }),
            }
        }
        if patch.spans.is_empty() {
            return Err(CutFallback::Walked);
        }
        // Old and new entries (twice the windows' runs: their lengths are
        // unchanged), at most a quarter of the list (the store's bound for
        // a splice).
        if held * 8 > len {
            return Err(CutFallback::Bound);
        }
        for k in 0..patch.spans.len() {
            self.plan_span(patch, k, painter, runs)?;
        }
        let (mut groups, mut entries, mut olds) = (self.groups.len(), self.entries.len(), 0);
        for span in &patch.spans {
            groups = groups + (span.g_hi - span.g_lo) as usize - (span.og1 - span.og0) as usize;
            entries = entries + (span.p_hi - span.p_lo) as usize - (span.oe1 - span.oe0) as usize;
            olds += (span.og1 - span.og0) as usize;
        }
        // The footprints the visit checks: the store's, and the departures
        // (at most the old window groups, and its runs) and left keys (at
        // most its runs) the apply adds; a quarter of the entries, as a cut.
        if (vacated + olds + 2 * held) * 4 > entries {
            return Err(CutFallback::Vacated);
        }
        debug_assert!(groups < LOCAL as usize, "group indices reach the LOCAL bit");
        let words = |n: usize| n.div_ceil(64);
        let fits = groups <= patch.room_g
            && entries <= patch.room_e
            && holds(&self.groups, groups)
            && holds(&self.trees, groups)
            && holds(&self.seed_count, groups)
            && holds(&self.touched_at, groups)
            && holds(&self.whole, groups)
            && holds(&self.carry, groups)
            && holds(&self.clean, groups)
            && (!self.chained
                || (holds(&self.chain_next, groups) && holds(&self.chain_prev, groups)))
            && holds(&self.work, words(groups))
            && holds(&self.rebase, words(groups))
            && holds(&self.keep, words(groups))
            && holds(&self.parents, words(groups))
            && holds(&self.entries, entries)
            && holds(&self.off, entries)
            && holds(&self.ids, entries)
            && holds(&self.prev, entries)
            && holds(&self.touched, entries)
            && holds(&self.cands, entries)
            && holds(&self.marks, words(entries))
            && holds(&self.seeds, words(entries))
            && holds(&self.vacated, vacated + olds + held)
            && self.departed.capacity() - self.departed.len() >= olds + held
            && holds(&self.left_keys, held)
            && self.rows_used.capacity() - self.rows_used.len() >= held
            && self.chain_used.capacity() - self.chain_used.len() >= patch.groups.len();
        if !fits {
            return Err(CutFallback::Capacity);
        }
        patch.new_g = groups;
        patch.new_e = entries;
        Ok(())
    }

    /// Plan span `k`: its old groups and entries, its new groups and pairs,
    /// and the checks that it can be patched (the module's doc).
    fn plan_span(
        &self,
        patch: &mut Patch,
        k: usize,
        painter: &[PRun],
        runs: &[RunInfo],
    ) -> Result<(), CutFallback> {
        let (s, r) = (patch.spans[k].s as usize, patch.spans[k].r as usize);
        let old = self.old_span(patch, s, r, painter)?;
        let (g_lo, p_lo) = (patch.groups.len() as u32, patch.pairs.len() as u32);
        self.group_span(patch, s, r, painter, runs, old.epoch)?;
        self.resync(patch, r, painter, runs, g_lo)?;
        self.match_tops(patch, g_lo, old.t_lo, old.t_hi)?;
        let span = &mut patch.spans[k];
        *span = Span {
            g_lo,
            g_hi: patch.groups.len() as u32,
            p_lo,
            p_hi: patch.pairs.len() as u32,
            ..old
        };
        Ok(())
    }

    /// Span `s..r`'s last cut: its epoch, the groups open at its start
    /// ([`Patch::start`]), the groups it opened and their entries, and its
    /// top groups, into a [`Span`]; or why it cannot be patched (a barrier,
    /// a run directly in an ancestor, a group opened at an epoch's root, a
    /// group another segment opened).
    fn old_span(
        &self,
        patch: &mut Patch,
        s: usize,
        r: usize,
        painter: &[PRun],
    ) -> Result<Span, CutFallback> {
        let before = self.barriers.partition_point(|&b| (b as usize) < s);
        if self.barriers.get(before).is_some_and(|&b| (b as usize) < r)
            || painter[s..r].iter().any(|entry| entry.slot == BARRIER)
        {
            return Err(CutFallback::Barrier);
        }
        let epoch = before as u32;
        // The groups open at the window's start: the chain of the group of
        // the entry before it. None at an epoch's first run: the window
        // then opens the epoch's root, open past it.
        patch.start.clear();
        if s > 0 && painter[s - 1].slot != BARRIER {
            self.chain_up(self.group_of[s - 1], &mut patch.start);
        }
        if patch.start.is_empty() {
            return Err(CutFallback::Opener);
        }
        // The last cut's window groups: from the first top group to the
        // last run's group, each opened by one of the window's segments.
        let (mut og0, mut og1) = (u32::MAX, 0u32);
        for p in s..r {
            let g = self.group_of[p];
            if g == NO_GROUP {
                return Err(CutFallback::Barrier);
            }
            if patch.start.contains(&g) {
                return Err(CutFallback::Ancestor);
            }
            og1 = og1.max(g + 1);
            let mut top = g;
            loop {
                let parent = self.groups[top as usize].parent;
                if parent == NO_GROUP {
                    return Err(CutFallback::Opener);
                }
                if patch.start.contains(&parent) {
                    break;
                }
                top = parent;
            }
            og0 = og0.min(top);
        }
        // Every group in og0..og1 was opened by a window run (a top is not
        // open at the window's start, and the groups are in opening
        // order), so its key names a window segment: checked in debug
        // builds only. The straddle checks are resync's.
        if cfg!(debug_assertions) {
            patch.segs.clear();
            for entry in &painter[s..r] {
                if patch.segs.last() != Some(&entry.seg) {
                    patch.segs.push(entry.seg);
                }
            }
            debug_assert!(
                (og0..og1).all(|g| {
                    let key = self.groups[g as usize].key;
                    patch.segs.contains(&((key >> 32) as u32))
                }),
                "a window group opened by another segment"
            );
        }
        let t_lo = patch.tops.len() as u32;
        for g in og0..og1 {
            let group = &self.groups[g as usize];
            if group.parent < og0 {
                patch.tops.push((g, group.at));
            }
        }
        let t_hi = patch.tops.len() as u32;
        let (oe0, oe1) = (
            self.groups[og0 as usize].first,
            self.groups[og1 as usize - 1].end,
        );
        Ok(Span {
            s: s as u32,
            r: r as u32,
            og0,
            og1,
            oe0,
            oe1,
            t_lo,
            t_hi,
            epoch,
            ..Span::default()
        })
    }

    /// Span `s..r`'s runs grouped as [`Self::build_groups`] groups them,
    /// from the groups open at its start, into the patch's new groups and
    /// pairs (their carry, clean and child marks, the keys its runs left
    /// and the footprints they took to another container); or
    /// [`CutFallback::Ancestor`] for a run directly in an ancestor.
    fn group_span(
        &self,
        patch: &mut Patch,
        s: usize,
        r: usize,
        painter: &[PRun],
        runs: &[RunInfo],
        epoch: u32,
    ) -> Result<(), CutFallback> {
        let g_lo = patch.groups.len() as u32;
        patch.stack.clear();
        patch.stack.extend_from_slice(&patch.start);
        let mut seg_first = s;
        for p in s..r {
            let entry = painter[p];
            if p > s && painter[p - 1].seg != entry.seg {
                seg_first = p;
            }
            let info = &runs[entry.run as usize];
            let container = self.containers.get(info.row).container;
            let top = patch
                .stack
                .last()
                .map(|&g| self.container_in(patch, g_lo, g));
            if top != Some(container) {
                self.chain_of(container, &mut patch.chain);
                let mut common = 0;
                while common < patch.stack.len()
                    && common < patch.chain.len()
                    && self.container_in(patch, g_lo, patch.stack[common]) == patch.chain[common]
                {
                    common += 1;
                }
                patch.stack.truncate(common);
                let kept = !info.stale
                    && info.group == group_key(entry.seg, p - seg_first, patch.chain.len() - 1);
                for depth in common..patch.chain.len() {
                    let Some(&parent) = patch.stack.last() else {
                        return Err(CutFallback::Opener);
                    };
                    let local = patch.groups.len() as u32 - g_lo;
                    let key = group_key(entry.seg, p - seg_first, depth);
                    patch.groups.push(Group {
                        container: patch.chain[depth],
                        parent,
                        key,
                        epoch,
                        ..BLANK
                    });
                    patch.carry.push(if kept { CANDIDATE } else { NO_GROUP });
                    patch.clean.push(true);
                    patch.has_child.push(false);
                    if parent & LOCAL != 0 {
                        patch.has_child[(g_lo + (parent & !LOCAL)) as usize] = true;
                        patch.pairs.push((parent, GROUP | local));
                        patch.pair_ids.push(key);
                    }
                    patch.stack.push(LOCAL | local);
                }
            }
            let g = *patch.stack.last().expect("a group is open");
            if g & LOCAL == 0 {
                return Err(CutFallback::Ancestor);
            }
            let i = (g_lo + (g & !LOCAL)) as usize;
            patch.pairs.push((g, p as u32));
            patch.pair_ids.push(run_id(entry.seg, p - seg_first));
            let key = patch.groups[i].key;
            if !info.stale
                && info.container == container
                && info.group != key
                && patch.left.last() != Some(&info.group)
            {
                patch.left.push(info.group);
            }
            // A backstop: in 4a a changed run comes reset (no container,
            // the store vacated its footprint) and a clean run whose
            // container changed regroups, so nothing departs here yet.
            if info.container != container && info.container != NO_CONTAINER {
                patch.departed.push((info.container, info.foot));
            }
            if info.stale
                || info.container != container
                || info.group != key
                || self.containers.row_dirty(info.row)
            {
                patch.clean[i] = false;
            }
        }
        Ok(())
    }

    /// Resync after a span that ends at `r`, its new groups from `g_lo`:
    /// the groups open for the next run are the last cut's, none opened in
    /// the span ([`CutFallback::Straddle`], [`CutFallback::Opener`]).
    fn resync(
        &self,
        patch: &mut Patch,
        r: usize,
        painter: &[PRun],
        runs: &[RunInfo],
        g_lo: u32,
    ) -> Result<(), CutFallback> {
        if r < painter.len() && painter[r].slot != BARRIER {
            let info = &runs[painter[r].run as usize];
            self.chain_of(self.containers.get(info.row).container, &mut patch.chain);
            self.chain_up(self.group_of[r - 1], &mut patch.end);
            let mut common = 0;
            while common < patch.stack.len()
                && common < patch.chain.len()
                && self.container_in(patch, g_lo, patch.stack[common]) == patch.chain[common]
            {
                common += 1;
            }
            let mut was = 0;
            while was < patch.end.len()
                && was < patch.chain.len()
                && self.groups[patch.end[was] as usize].container == patch.chain[was]
            {
                was += 1;
            }
            if was != common {
                return Err(CutFallback::Straddle);
            }
            for depth in 0..common {
                let g = patch.stack[depth];
                if g & LOCAL != 0 {
                    return Err(CutFallback::Opener);
                }
                if g != patch.end[depth] {
                    return Err(CutFallback::Straddle);
                }
            }
        }
        Ok(())
    }

    /// The span's new top groups (from `g_lo`, those whose parent is an
    /// ancestor) are its old ones (`t_lo..t_hi` of [`Patch::tops`]), one for
    /// one, by key, container and parent: their parents' entries keep their
    /// count and identities ([`CutFallback::Ancestor`]).
    fn match_tops(
        &self,
        patch: &Patch,
        g_lo: u32,
        t_lo: u32,
        t_hi: u32,
    ) -> Result<(), CutFallback> {
        let mut t = t_lo as usize;
        for group in &patch.groups[g_lo as usize..] {
            if group.parent & LOCAL != 0 {
                continue;
            }
            if t == t_hi as usize {
                return Err(CutFallback::Ancestor);
            }
            let was = &self.groups[patch.tops[t].0 as usize];
            if was.key != group.key
                || was.container != group.container
                || was.parent != group.parent
            {
                return Err(CutFallback::Ancestor);
            }
            t += 1;
        }
        if t != t_hi as usize {
            return Err(CutFallback::Ancestor);
        }
        Ok(())
    }

    /// The container of `g`: an old group, or a [`LOCAL`] place among the
    /// span's new groups from `g_lo`.
    fn container_in(&self, patch: &Patch, g_lo: u32, g: u32) -> u32 {
        if g & LOCAL == 0 {
            self.groups[g as usize].container
        } else {
            patch.groups[(g_lo + (g & !LOCAL)) as usize].container
        }
    }

    /// `container`'s chain, the root first, into `chain`.
    fn chain_of(&self, container: u32, chain: &mut Vec<u32>) {
        chain.clear();
        let mut at = container;
        while at != ROOT && chain.len() < MAX_DEPTH {
            chain.push(at);
            at = self.containers.parent_of(at);
        }
        chain.push(ROOT);
        chain.reverse();
    }

    /// Group `g` and its parents, the root first, into `chain`.
    fn chain_up(&self, g: u32, chain: &mut Vec<u32>) {
        chain.clear();
        let mut at = g;
        while at != NO_GROUP {
            chain.push(at);
            at = self.groups[at as usize].parent;
        }
        chain.reverse();
    }

    /// The planned patch, applied: the old window groups stashed, the
    /// groups and entries moved, the moved indices fixed, the new window
    /// groups placed, the rows and chains relinked, and the window groups
    /// matched to the stash.
    fn apply(&mut self, patch: &mut Patch, painter: &[PRun], runs: &[RunInfo]) {
        let (old_g, old_e) = (self.groups.len(), self.entries.len());
        let (new_g, new_e) = (patch.new_g, patch.new_e);
        self.stash(patch);
        patch.g_splices.clear();
        patch.e_splices.clear();
        for span in &patch.spans {
            patch.g_splices.push(Splice {
                at: span.og0,
                old: span.og1 - span.og0,
                new: span.g_hi - span.g_lo,
            });
            patch.e_splices.push(Splice {
                at: span.oe0,
                old: span.oe1 - span.oe0,
                new: span.p_hi - span.p_lo,
            });
        }
        // Groups.
        let (g_top, e_top) = (old_g.max(new_g), old_e.max(new_e));
        self.groups.resize(g_top, BLANK);
        let groups = &mut self.groups;
        move_stretches(&patch.g_splices, old_g, |from, to, by| {
            groups.copy_within(from..to, from.wrapping_add_signed(by));
        });
        self.groups.truncate(new_g);
        while self.trees.len() < g_top {
            let tree = if self.old_trees.len() > patch.stash {
                self.old_trees.pop().unwrap_or_default()
            } else {
                BoundsTree::default()
            };
            self.trees.push(tree);
        }
        let trees = &mut self.trees;
        move_stretches(&patch.g_splices, old_g, |from, to, by| {
            swap_stretch(trees, from, to, by);
        });
        if self.chained {
            for list in [&mut self.chain_next, &mut self.chain_prev] {
                list.resize(g_top, NO_GROUP);
                move_stretches(&patch.g_splices, old_g, |from, to, by| {
                    list.copy_within(from..to, from.wrapping_add_signed(by));
                });
                list.truncate(new_g);
            }
        }
        // Entries.
        self.entries.resize(e_top, 0);
        self.off.resize(e_top, 0);
        self.ids.resize(e_top, 0);
        let (entries, off, ids) = (&mut self.entries, &mut self.off, &mut self.ids);
        move_stretches(&patch.e_splices, old_e, |from, to, by| {
            let at = from.wrapping_add_signed(by);
            entries.copy_within(from..to, at);
            off.copy_within(from..to, at);
            ids.copy_within(from..to, at);
        });
        self.entries.truncate(new_e);
        self.off.truncate(new_e);
        self.ids.truncate(new_e);
        // The per-group and per-entry state, clear between updates: sized.
        let words = |n: usize| n.div_ceil(64);
        self.prev.resize(new_e, EMPTY);
        self.marks.resize(words(new_e), 0);
        self.seeds.resize(words(new_e), 0);
        self.seed_count.resize(new_g, 0);
        self.touched_at.resize(new_g, (0, 0));
        self.whole.resize(new_g, false);
        self.work.resize(words(new_g), 0);
        self.rebase.resize(words(new_g), 0);
        self.carry.resize(new_g, NO_GROUP);
        self.clean.resize(new_g, true);
        self.parents.resize(words(new_g), 0);
        // Every group kept but the window groups the cut layers.
        self.keep.clear();
        self.keep.resize(words(new_g), u64::MAX);
        if new_g % 64 != 0 {
            self.keep[new_g / 64] = (1 << (new_g % 64)) - 1;
        }
        self.sweep(patch);
        self.place(patch);
        for span in &patch.spans {
            for p in span.s as usize..span.r as usize {
                self.move_row(p, runs[painter[p].run as usize].row);
            }
        }
        if self.chained {
            let mut dg = 0i64;
            for span in &patch.spans {
                let ng0 = (i64::from(span.og0) + dg) as usize;
                let count = (span.g_hi - span.g_lo) as usize;
                for g in ng0..ng0 + count {
                    self.chain_in(g);
                }
                dg += count as i64 - i64::from(span.og1 - span.og0);
            }
        }
        self.left_keys.clear();
        self.left_keys.extend_from_slice(&patch.left);
        self.left_keys.sort_unstable();
        self.left_keys.dedup();
        for at in 0..patch.departed.len() {
            let (container, foot) = patch.departed[at];
            self.depart(container, foot);
        }
        self.carry_windows(patch);
    }

    /// The old window groups, their entries (offsets and identities) and
    /// their trees into the `old_*` lists, renumbered from 0 span after
    /// span, as the carry and keep read the last cut's
    /// ([`Self::find_old`], [`Self::keep_whole`]); each off its chain. A
    /// top group's parent is none there: it is matched in its place, and
    /// no other group is matched to it.
    fn stash(&mut self, patch: &mut Patch) {
        self.old_groups.clear();
        self.old_off.clear();
        self.old_entries.clear();
        self.old_ids.clear();
        for span in &patch.spans {
            let (sg0, se0) = (self.old_groups.len() as u32, self.old_off.len() as u32);
            let (og0, og1, oe0) = (span.og0, span.og1, span.oe0);
            for g in og0..og1 {
                let mut group = self.groups[g as usize];
                group.first = group.first - oe0 + se0;
                group.end = group.end - oe0 + se0;
                if group.parent >= og0 && group.parent != NO_GROUP {
                    group.parent = group.parent - og0 + sg0;
                    group.at = group.at - oe0 + se0;
                } else {
                    group.parent = NO_GROUP;
                    group.at = NO_ENTRY;
                }
                self.old_groups.push(group);
                if self.chained {
                    self.unchain(g as usize);
                }
            }
            for e in span.oe0 as usize..span.oe1 as usize {
                let entry = self.entries[e];
                self.old_entries.push(if entry & GROUP == 0 {
                    entry
                } else {
                    GROUP | ((entry & !GROUP) - og0 + sg0)
                });
                self.old_ids.push(self.ids[e]);
                self.old_off.push(self.off[e]);
            }
            for (at, g) in (og0..og1).enumerate() {
                let o = sg0 as usize + at;
                if self.old_trees.len() <= o {
                    self.old_trees.push(BoundsTree::default());
                }
                std::mem::swap(&mut self.trees[g as usize], &mut self.old_trees[o]);
            }
        }
        patch.stash = self.old_groups.len();
        // The stash's groups by segment, for `old_by_key`.
        for &seg in &self.seg_used {
            self.seg_groups[seg as usize] = (NO_GROUP, NO_GROUP);
        }
        self.seg_used.clear();
        for (o, old) in self.old_groups.iter().enumerate() {
            let seg = (old.key >> 32) as usize;
            if seg >= self.seg_groups.len() {
                self.seg_groups.resize(seg + 1, (NO_GROUP, NO_GROUP));
            }
            let stretch = &mut self.seg_groups[seg];
            if stretch.0 == NO_GROUP {
                *stretch = (o as u32, o as u32 + 1);
                self.seg_used.push(seg as u32);
            } else if stretch.1 == o as u32 {
                stretch.1 += 1;
            }
        }
    }

    /// Fix the groups between spans whose index or entries moved: each
    /// one's entry range, parent, place in its parent and that entry, its
    /// runs' group and position, its children that no stretch fixes, and
    /// its chain links; then the epochs' roots.
    fn sweep(&mut self, patch: &mut Patch) {
        patch.stretches.clear();
        let (mut dg, mut de) = (0i64, 0i64);
        for k in 0..patch.spans.len() {
            let span = patch.spans[k];
            dg += i64::from(span.g_hi - span.g_lo) - i64::from(span.og1 - span.og0);
            de += i64::from(span.p_hi - span.p_lo) - i64::from(span.oe1 - span.oe0);
            if dg == 0 && de == 0 {
                continue;
            }
            let from = (i64::from(span.og1) + dg) as u32;
            let to = patch
                .spans
                .get(k + 1)
                .map_or(self.groups.len() as u32, |next| {
                    (i64::from(next.og0) + dg) as u32
                });
            if from < to {
                patch.stretches.push(Stretch { from, to, de });
            }
        }
        for at in 0..patch.stretches.len() {
            let stretch = patch.stretches[at];
            for g in stretch.from..stretch.to {
                self.sweep_group(patch, g as usize, stretch.de);
            }
            patch.moved += stretch.to - stretch.from;
        }
        if !patch.stretches.is_empty() {
            for at in 0..self.roots.len() {
                let root = self.roots[at];
                self.roots[at] = patch.map_g(root).expect("no window holds a root");
            }
        }
    }

    /// One group of a stretch ([`Self::sweep`]), its entries moved by `de`.
    fn sweep_group(&mut self, patch: &Patch, g: usize, de: i64) {
        let mut group = self.groups[g];
        group.first = (i64::from(group.first) + de) as u32;
        group.end = (i64::from(group.end) + de) as u32;
        if group.parent != NO_GROUP {
            group.parent = patch
                .map_g(group.parent)
                .expect("a moved group's parent is no window's");
            group.at = patch
                .map_e(group.at)
                .expect("a moved group's entry is no window's");
            self.entries[group.at as usize] = GROUP | g as u32;
        }
        self.groups[g] = group;
        for e in group.first as usize..group.end as usize {
            let entry = self.entries[e];
            if entry & GROUP == 0 {
                self.group_of[entry as usize] = g as u32;
                self.pos_of[entry as usize] = e as u32;
            } else if let Some(child) = patch.map_g(entry & !GROUP) {
                // A child no stretch fixes is fixed here; a window's top
                // group is placed after.
                if !patch.swept(child) {
                    self.entries[e] = GROUP | child;
                    let child = &mut self.groups[child as usize];
                    child.parent = g as u32;
                    child.at = e as u32;
                }
            }
        }
        if self.chained {
            let link = |at: u32| {
                if at == NO_GROUP {
                    NO_GROUP
                } else {
                    patch.map_g(at).expect("no window group is on a chain")
                }
            };
            let (next, prev) = (link(self.chain_next[g]), link(self.chain_prev[g]));
            self.chain_next[g] = next;
            self.chain_prev[g] = prev;
            if prev == NO_GROUP {
                self.chain_head[chain_slot(group.container)] = g as u32;
            } else if !patch.swept(prev) {
                self.chain_next[prev as usize] = g as u32;
            }
            if next != NO_GROUP && !patch.swept(next) {
                self.chain_prev[next as usize] = g as u32;
            }
        }
    }

    /// Each span's new groups and entries, in their places: the entries
    /// counted by group, then placed in painter's order, each child's place
    /// and each run's group and position noted; each top group in its old
    /// one's place in its parent.
    fn place(&mut self, patch: &mut Patch) {
        let (mut dg, mut de) = (0i64, 0i64);
        for k in 0..patch.spans.len() {
            let span = patch.spans[k];
            let ng0 = (i64::from(span.og0) + dg) as u32;
            let ne0 = (i64::from(span.oe0) + de) as u32;
            let count = (span.g_hi - span.g_lo) as usize;
            let (g_lo, p_lo, p_hi) = (span.g_lo as usize, span.p_lo as usize, span.p_hi as usize);
            patch.counts.clear();
            patch.counts.resize(count, 0);
            for &(parent, _) in &patch.pairs[p_lo..p_hi] {
                patch.counts[(parent & !LOCAL) as usize] += 1;
            }
            let mut at = ne0;
            for i in 0..count {
                let mut group = patch.groups[g_lo + i];
                group.first = at;
                group.end = at;
                at += patch.counts[i];
                group.parent = if group.parent & LOCAL != 0 {
                    ng0 + (group.parent & !LOCAL)
                } else {
                    patch
                        .map_g(group.parent)
                        .expect("a window's ancestor is no window's")
                };
                let g = ng0 as usize + i;
                self.groups[g] = group;
                self.carry[g] = patch.carry[g_lo + i];
                self.clean[g] = patch.clean[g_lo + i];
                let (word, bit_at) = (g / 64, g % 64);
                if patch.has_child[g_lo + i] {
                    self.parents[word] |= 1 << bit_at;
                } else {
                    self.parents[word] &= !(1 << bit_at);
                }
                self.keep[word] &= !(1 << bit_at);
            }
            for (&(parent, entry), &id) in patch.pairs[p_lo..p_hi]
                .iter()
                .zip(&patch.pair_ids[p_lo..p_hi])
            {
                let g = (ng0 + (parent & !LOCAL)) as usize;
                let pos = self.groups[g].end;
                self.groups[g].end += 1;
                if entry & GROUP == 0 {
                    self.entries[pos as usize] = entry;
                    self.group_of[entry as usize] = g as u32;
                    self.pos_of[entry as usize] = pos;
                } else {
                    let child = ng0 + (entry & !GROUP);
                    self.entries[pos as usize] = GROUP | child;
                    self.groups[child as usize].at = pos;
                }
                self.ids[pos as usize] = id;
            }
            let mut t = span.t_lo as usize;
            for i in 0..count {
                if patch.groups[g_lo + i].parent & LOCAL != 0 {
                    continue;
                }
                let at = patch
                    .map_e(patch.tops[t].1)
                    .expect("a top group's entry is its ancestor's");
                t += 1;
                let g = ng0 + i as u32;
                self.groups[g as usize].at = at;
                self.entries[at as usize] = GROUP | g;
            }
            dg += count as i64 - i64::from(span.og1 - span.og0);
            de += (p_hi - p_lo) as i64 - i64::from(span.oe1 - span.oe0);
        }
    }

    /// Fill `row_of`, `row_prev` and the `row_listed` bits from the row
    /// lists the last cut left, once after it (the first patch): a walk of
    /// the listed entries, in room the cut reserved by painter entry.
    /// Entries on no list (a row past the table) read [`NO_ROW`]. The
    /// patches after it keep all three; the next cut clears the bits.
    fn link_rows(&mut self, entries: usize) {
        if self.rows_linked {
            // A patch keeps the painter list's length (its windows keep
            // their run counts), so the links still cover every entry.
            debug_assert_eq!(self.row_of.len(), entries, "the row links' length");
            return;
        }
        self.rows_linked = true;
        self.row_of.clear();
        self.row_of.resize(entries, NO_ROW);
        if self.row_prev.len() < entries {
            self.row_prev.resize(entries, NO_ENTRY);
        }
        for &row in &self.rows_used {
            set_bit(&mut self.row_listed, row as usize);
            let (mut prev, mut p) = (NO_ENTRY, self.row_head[row as usize]);
            while p != NO_ENTRY {
                self.row_of[p as usize] = row;
                self.row_prev[p as usize] = prev;
                prev = p;
                p = self.row_next[p as usize];
            }
        }
    }

    /// Fill `chain_prev` and the `chain_listed` bits from the container
    /// chains, once after they are built (by the first incremental update
    /// after a cut that needs them): a walk of every chain, in room the cut
    /// reserved by group. Nothing before chains are built; the patches
    /// after it keep both, and the next cut clears the bits.
    fn link_chains(&mut self) {
        if !self.chained || self.chains_linked {
            return;
        }
        self.chains_linked = true;
        self.chain_prev.clear();
        self.chain_prev.resize(self.chain_next.len(), NO_GROUP);
        for &slot in &self.chain_used {
            set_bit(&mut self.chain_listed, slot as usize);
            let (mut prev, mut g) = (NO_GROUP, self.chain_head[slot as usize]);
            while g != NO_GROUP {
                self.chain_prev[g as usize] = prev;
                prev = g;
                g = self.chain_next[g as usize];
            }
        }
    }

    /// Painter entry `p`, whose run is now on `row`, off its old row's list
    /// and onto the head of `row`'s.
    fn move_row(&mut self, p: usize, row: u32) {
        let was = self.row_of[p];
        if was == row {
            return;
        }
        self.row_of[p] = row;
        let rows = self.row_head.len();
        if (was as usize) < rows {
            let (prev, next) = (self.row_prev[p], self.row_next[p]);
            if prev == NO_ENTRY {
                self.row_head[was as usize] = next;
            } else {
                self.row_next[prev as usize] = next;
            }
            if next != NO_ENTRY {
                self.row_prev[next as usize] = prev;
            }
        }
        if (row as usize) < rows {
            let head = self.row_head[row as usize];
            self.row_head[row as usize] = p as u32;
            self.row_next[p] = head;
            self.row_prev[p] = NO_ENTRY;
            if head != NO_ENTRY {
                self.row_prev[head as usize] = p as u32;
            } else if !bit(&self.row_listed, row as usize) {
                set_bit(&mut self.row_listed, row as usize);
                self.rows_used.push(row);
            }
        }
    }

    /// Group `g` onto its container's chain, at the head.
    fn chain_in(&mut self, g: usize) {
        let slot = chain_slot(self.groups[g].container);
        let head = self.chain_head[slot];
        self.chain_next[g] = head;
        self.chain_prev[g] = NO_GROUP;
        if head != NO_GROUP {
            self.chain_prev[head as usize] = g as u32;
        } else if !bit(&self.chain_listed, slot) {
            set_bit(&mut self.chain_listed, slot);
            self.chain_used.push(slot as u32);
        }
        self.chain_head[slot] = g as u32;
    }

    /// Group `g` off its container's chain.
    fn unchain(&mut self, g: usize) {
        let (prev, next) = (self.chain_prev[g], self.chain_next[g]);
        if prev == NO_GROUP {
            self.chain_head[chain_slot(self.groups[g].container)] = next;
        } else {
            self.chain_next[prev as usize] = next;
        }
        if next != NO_GROUP {
            self.chain_prev[next as usize] = prev;
        }
    }

    /// Match the new window groups to the stash, as a cut matches its
    /// groups to the last cut's ([`Self::carry_children`]): a top group to
    /// the old one in its place, any other through its key
    /// ([`Self::find_old`]) or its parent's keep; then each kept whole or
    /// given a tree, the stash's children nothing took departed, and the
    /// stash's trees nothing took given to the groups that carry none.
    fn carry_windows(&mut self, patch: &Patch) {
        let olds = patch.stash;
        self.taken.clear();
        self.taken.resize(olds.div_ceil(64), 0);
        self.uncarried.clear();
        self.cut_carried = 0;
        #[cfg(feature = "testing")]
        {
            self.window_kept = 0;
            self.window_tops_based = 0;
            self.window_departed = 0;
        }
        let (mut dg, mut sg0, mut next) = (0i64, 0u32, 0usize);
        for span in &patch.spans {
            let ng0 = (i64::from(span.og0) + dg) as usize;
            let count = (span.g_hi - span.g_lo) as usize;
            let mut t = span.t_lo as usize;
            for i in 0..count {
                let g = ng0 + i;
                let o = if patch.groups[span.g_lo as usize + i].parent & LOCAL == 0 {
                    let o = sg0 + (patch.tops[t].0 - span.og0);
                    t += 1;
                    o
                } else {
                    match self.carry[g] {
                        CANDIDATE => self.find_old(g, &mut next),
                        o => o,
                    }
                };
                self.carry[g] = o;
                if o == NO_GROUP {
                    self.uncarried.push(g as u32);
                    continue;
                }
                next = o as usize + 1;
                let o = o as usize;
                set_bit(&mut self.taken, o);
                let old = self.old_groups[o];
                let group = &mut self.groups[g];
                group.foot = old.foot;
                group.top = old.top;
                group.bot = old.bot;
                group.profile_at = old.profile_at;
                group.base = old.base;
                self.cut_carried += u32::from(group.parent != NO_GROUP);
                let kept = self.keep_whole(g, o);
                #[cfg(feature = "testing")]
                {
                    self.window_kept += u32::from(kept);
                    // A top group (none above it in the stash) kept whole
                    // with a base and a child: only the carry above gives
                    // it its base, as nothing rebases it.
                    let (lo, hi) = (self.groups[g].first as usize, self.groups[g].end as usize);
                    self.window_tops_based += u32::from(
                        kept && old.parent == NO_GROUP
                            && old.base != 0
                            && self.entries[lo..hi].iter().any(|&entry| entry & GROUP != 0),
                    );
                }
                if !kept {
                    self.take_tree(g, o);
                }
            }
            sg0 += span.og1 - span.og0;
            dg += count as i64 - i64::from(span.og1 - span.og0);
        }
        for word in 0..self.taken.len() {
            let mut free = !self.taken[word];
            while free != 0 {
                let o = word * 64 + free.trailing_zeros() as usize;
                free &= free - 1;
                if o >= olds {
                    break;
                }
                let old = self.old_groups[o];
                if old.parent != NO_GROUP && !bounds_tree::is_empty(&old.foot) {
                    let container = self.old_groups[old.parent as usize].container;
                    self.depart(container, old.foot);
                }
                #[cfg(feature = "testing")]
                {
                    self.window_departed +=
                        u32::from(old.parent != NO_GROUP && !bounds_tree::is_empty(&old.foot));
                }
            }
        }
        self.reuse_trees();
    }

    /// Whether painter entry `p`'s group is a window group the patched cut
    /// layers (its runs are its own seeds).
    fn layered(&self, p: usize) -> bool {
        let g = self.group_of[p];
        g != NO_GROUP && !bit(&self.keep, g as usize)
    }

    /// The patched cut's layering: the window groups layered as on a cut,
    /// everything else as an incremental update visits it, from the seeds;
    /// then the bases and absolute layers from the groups it changed.
    fn visit_patched(
        &mut self,
        painter: &[PRun],
        runs: &mut [RunInfo],
        vacated: &[(u32, Bounds)],
        reshaped: &[(u32, u32)],
        report: &mut LayerReport,
    ) {
        report.patched = true;
        report.moved = self.patch.moved;
        report.carried = self.cut_carried;
        debug_assert!(
            self.marks.iter().all(|&bits| bits == 0) && self.seeds.iter().all(|&bits| bits == 0),
            "marks or seeds left"
        );
        self.vacated.clear();
        self.vacated.extend_from_slice(vacated);
        self.vacated.extend_from_slice(&self.departed);
        self.vacated
            .sort_unstable_by_key(|&(container, _)| container);
        self.touched.clear();
        self.stepwise = false;
        self.cutting = true;
        let mut dg = 0i64;
        for k in 0..self.patch.spans.len() {
            let span = self.patch.spans[k];
            let ng0 = (i64::from(span.og0) + dg) as usize;
            let count = (span.g_hi - span.g_lo) as usize;
            for g in ng0..ng0 + count {
                if !bit(&self.keep, g) {
                    set_bit(&mut self.work, g);
                }
            }
            dg += count as i64 - i64::from(span.og1 - span.og0);
        }
        for &(start, end) in reshaped {
            for p in start as usize..end as usize {
                if !self.layered(p) {
                    self.seed_run(p, painter, runs, report);
                }
            }
        }
        for at in 0..self.containers.dirty_rows.len() {
            let row = self.containers.dirty_rows[at] as usize;
            let mut p = self.row_head.get(row).copied().unwrap_or(NO_ENTRY);
            while p != NO_ENTRY {
                if !self.layered(p as usize) {
                    self.seed_run(p as usize, painter, runs, report);
                }
                p = self.row_next[p as usize];
            }
        }
        if !self.containers.dirty_entries.is_empty() {
            self.chain_groups(report);
            for at in 0..self.containers.dirty_entries.len() {
                self.mark_groups_of(self.containers.dirty_entries[at]);
            }
        }
        // Children before their parents, from the last group down.
        let (mut below, mut visits) = (self.groups.len(), 0u32);
        while let Some(g) = take_last(&mut self.work, 0, below) {
            below = g;
            visits += 1;
            report.groups += 1;
            set_bit(&mut self.rebase, g);
            if bit(&self.keep, g) {
                self.stepwise = true;
                self.layer_group_incremental(g, painter, runs, report);
                self.stepwise = false;
            } else {
                self.layer_group(g, painter, runs, false, true, report);
                self.whole[g] = true;
            }
        }
        self.cutting = false;
        debug_assert!(self.work.iter().all(|&bits| bits == 0), "work left");
        for at in 0..self.barriers.len() {
            let p = self.barriers[at] as usize;
            self.barrier_footprint(p, painter, runs, false, report);
        }
        #[cfg(feature = "testing")]
        {
            self.visited.clear();
            self.visited.resize(self.groups.len().div_ceil(64), 0);
        }
        let before = report.groups;
        self.absolute_incremental(report);
        report.rebased = report.groups - before;
        report.changed = true;
        // A window may have dropped an epoch's highest entry without a
        // layer changing.
        self.max_rough = true;
        report.kept = (self.groups.len() as u32).saturating_sub(visits);
        debug_assert!(self.rebase.iter().all(|&bits| bits == 0), "bases left");
        debug_assert!(
            self.seed_count.iter().all(|&n| n == 0)
                && self.whole.iter().all(|&whole| !whole)
                && self.touched_at.iter().all(|&range| range == (0, 0)),
            "per-group state left"
        );
        debug_assert!(self.absolute_holds(painter), "absolute layers differ");
        debug_assert!(
            self.cut_holds(painter, runs),
            "the patched cut differs from a cut"
        );
        debug_assert!(
            self.lists_hold(painter, runs),
            "the row or chain lists differ"
        );
        debug_assert!(
            (0..self.groups.len()).all(|g| self.kept_holds(g, painter, runs)),
            "a group differs from its entries"
        );
    }

    /// The groups, entries and indices hold what a cut of `painter` would
    /// build (a debug check of the patched cut, F-771 step 4a): the painter
    /// list grouped again, as [`Self::build_groups`] groups it, each group
    /// opened checked against the one at its index (container, parent, key,
    /// epoch, entry range and place in its parent), and each entry against
    /// its place in its group (painter's order), its identity and its
    /// run's group and position. Allocates nothing: the stack is an array.
    pub(super) fn cut_holds(&self, painter: &[PRun], runs: &[RunInfo]) -> bool {
        let mut stack = [NO_GROUP; MAX_DEPTH + 1];
        // Per stack level: the position its group's next entry must be at.
        let mut next = [0u32; MAX_DEPTH + 1];
        let mut chain = [ROOT; MAX_DEPTH + 1];
        let (mut depth, mut opened, mut epoch, mut seg_first) = (0usize, 0usize, 0u32, 0usize);
        // The roots met: one an epoch that holds a run.
        let mut rooted = 0usize;
        // A group closed holds no entry past the ones placed in it.
        let closed = |stack: &[u32], next: &[u32], from: usize, to: usize| {
            (from..to).all(|level| next[level] == self.groups[stack[level] as usize].end)
        };
        let mut holds = self.groups.first().is_none_or(|group| group.first == 0)
            && self
                .groups
                .windows(2)
                .all(|pair| pair[0].end == pair[1].first)
            && self
                .groups
                .last()
                .is_none_or(|group| group.end as usize == self.entries.len());
        for (p, entry) in painter.iter().enumerate() {
            if !holds {
                return false;
            }
            if p == 0 || painter[p - 1].seg != entry.seg {
                seg_first = p;
            }
            if entry.slot == BARRIER {
                holds &= closed(&stack, &next, 0, depth) && self.group_of[p] == NO_GROUP;
                depth = 0;
                epoch += 1;
                continue;
            }
            let container = self.containers.get(runs[entry.run as usize].row).container;
            let top = (depth > 0).then(|| self.groups[stack[depth - 1] as usize].container);
            if top != Some(container) {
                let mut len = 0;
                let mut at = container;
                while at != ROOT && len < MAX_DEPTH {
                    chain[len] = at;
                    len += 1;
                    at = self.containers.parent_of(at);
                }
                chain[len] = ROOT;
                len += 1;
                chain[..len].reverse();
                let mut common = 0;
                while common < depth
                    && common < len
                    && self.groups[stack[common] as usize].container == chain[common]
                {
                    common += 1;
                }
                holds &= closed(&stack, &next, common, depth);
                depth = common;
                for level in common..len {
                    let g = opened;
                    opened += 1;
                    let Some(group) = self.groups.get(g) else {
                        return false;
                    };
                    let key = group_key(entry.seg, p - seg_first, level);
                    let parent = if level == 0 {
                        NO_GROUP
                    } else {
                        stack[level - 1]
                    };
                    holds &= group.container == chain[level]
                        && group.parent == parent
                        && group.key == key
                        && group.epoch == epoch;
                    if parent == NO_GROUP {
                        holds &= self.roots.get(rooted) == Some(&(g as u32));
                        rooted += 1;
                    } else {
                        let pos = next[level - 1];
                        next[level - 1] += 1;
                        holds &= group.at == pos
                            && pos < self.groups[parent as usize].end
                            && self.entries[pos as usize] == GROUP | g as u32
                            && self.ids[pos as usize] == key;
                    }
                    stack[level] = g as u32;
                    next[level] = group.first;
                    depth = level + 1;
                }
            }
            let g = stack[depth - 1];
            let pos = next[depth - 1];
            next[depth - 1] += 1;
            holds &= self.group_of[p] == g
                && self.pos_of[p] == pos
                && pos < self.groups[g as usize].end
                && self.entries[pos as usize] == p as u32
                && self.ids[pos as usize] == run_id(entry.seg, p - seg_first);
        }
        holds
            && closed(&stack, &next, 0, depth)
            && opened == self.groups.len()
            && self.roots.len() == rooted
    }

    /// The row lists and the container chains hold every entry and group
    /// once, on its row and its container's chain, linked both ways (a
    /// debug check of the patched cut, F-771 step 4a). Allocates nothing.
    pub(super) fn lists_hold(&self, painter: &[PRun], runs: &[RunInfo]) -> bool {
        let rows = self.row_head.len();
        let mut listed = 0usize;
        let mut on_rows = 0usize;
        for (p, entry) in painter.iter().enumerate() {
            let row = runs[entry.run as usize].row;
            if (row as usize) >= rows {
                // On no list: its slot reads off the table too.
                if (self.row_of[p] as usize) < rows {
                    return false;
                }
                continue;
            }
            if self.row_of[p] != row {
                return false;
            }
            on_rows += 1;
            let (prev, next) = (self.row_prev[p], self.row_next[p]);
            let linked = if prev == NO_ENTRY {
                self.row_head[row as usize] == p as u32
            } else {
                self.row_next[prev as usize] == p as u32 && self.row_of[prev as usize] == row
            };
            if !linked || (next != NO_ENTRY && self.row_prev[next as usize] != p as u32) {
                return false;
            }
        }
        for &row in &self.rows_used {
            if !bit(&self.row_listed, row as usize) {
                return false;
            }
            let mut p = self.row_head[row as usize];
            while p != NO_ENTRY {
                listed += 1;
                if listed > on_rows {
                    return false;
                }
                p = self.row_next[p as usize];
            }
        }
        let heads = self
            .row_head
            .iter()
            .filter(|&&head| head != NO_ENTRY)
            .count();
        let bits: usize = self
            .row_listed
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum();
        if listed != on_rows || bits != self.rows_used.len() || heads > bits {
            return false;
        }
        if !self.chained {
            return true;
        }
        // Chains a patched update built are linked back by the next patch
        // ([`Self::link_chains`]): until then only their forward links hold.
        let mut chained = 0usize;
        for (g, group) in self.groups.iter().enumerate() {
            if !self.chains_linked {
                break;
            }
            let slot = chain_slot(group.container);
            let (prev, next) = (self.chain_prev[g], self.chain_next[g]);
            let linked = if prev == NO_GROUP {
                self.chain_head[slot] == g as u32
            } else {
                self.chain_next[prev as usize] == g as u32
                    && chain_slot(self.groups[prev as usize].container) == slot
            };
            if !linked || (next != NO_GROUP && self.chain_prev[next as usize] != g as u32) {
                return false;
            }
        }
        for &slot in &self.chain_used {
            if self.chains_linked && !bit(&self.chain_listed, slot as usize) {
                return false;
            }
            let mut g = self.chain_head[slot as usize];
            while g != NO_GROUP {
                chained += 1;
                if chained > self.groups.len() {
                    return false;
                }
                g = self.chain_next[g as usize];
            }
        }
        let bits: usize = self
            .chain_listed
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum();
        // Unlinked, no slot's bit is set: the cut cleared them.
        let listed = if self.chains_linked {
            self.chain_used.len()
        } else {
            0
        };
        chained == self.groups.len() && bits == listed
    }
}

#[cfg(test)]
mod tests {
    use super::{Splice, move_stretches, swap_stretch};

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % u64::from(n)) as u32
        }
    }

    /// Up to five splices of a list of `len`, in order and apart (a
    /// stretch between two may be empty), each of 0-3 old and 0-4 new
    /// elements.
    fn random_splices(rng: &mut Rng, len: u32) -> Vec<Splice> {
        let mut splices = Vec::new();
        let mut at = rng.below(4);
        for _ in 0..=rng.below(5) {
            let old = rng.below(4);
            if at + old > len {
                break;
            }
            splices.push(Splice {
                at,
                old,
                new: rng.below(5),
            });
            at += old + rng.below(4);
        }
        splices
    }

    /// `splices` applied to `0..len` in place, by copies and by swaps,
    /// against a copy into a new list: every element outside the splices'
    /// new places where the copy puts it; the swaps lose nothing.
    fn check(splices: &[Splice], len: u32) {
        let old: Vec<u32> = (0..len).collect();
        let (mut want, mut ours, mut at) = (Vec::new(), Vec::new(), 0usize);
        for splice in splices {
            want.extend_from_slice(&old[at..splice.at as usize]);
            ours.resize(want.len(), true);
            want.resize(want.len() + splice.new as usize, u32::MAX);
            ours.resize(want.len(), false);
            at = (splice.at + splice.old) as usize;
        }
        want.extend_from_slice(&old[at..]);
        ours.resize(want.len(), true);
        let top = want.len().max(len as usize);
        // Past the old list: values no old element has.
        let padded: Vec<u32> = (0..top as u32)
            .map(|at| if at < len { at } else { 1_000 + at })
            .collect();
        let mut copied = padded.clone();
        move_stretches(splices, len as usize, |from, to, by| {
            copied.copy_within(from..to, from.wrapping_add_signed(by));
        });
        let mut swapped = padded.clone();
        move_stretches(splices, len as usize, |from, to, by| {
            swap_stretch(&mut swapped, from, to, by);
        });
        let mut sorted = swapped.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, padded, "{splices:?}: the swaps lost an element");
        for (place, ((&want, &kept), (&copy, &swap))) in want
            .iter()
            .zip(&ours)
            .zip(copied.iter().zip(&swapped))
            .enumerate()
        {
            if kept {
                assert_eq!(copy, want, "{splices:?}: copied, at {place}");
                assert_eq!(swap, want, "{splices:?}: swapped, at {place}");
            }
        }
    }

    /// F-771 4a: the patch's in-place moves of the groups, the entries and
    /// the trees equal a copy into a new list for splices growing and
    /// shrinking in any order, empty stretches between them, the tail, and
    /// an upward shift past the next splice's old size (a +2 splice before
    /// one of old size 1, which a single front-to-back pass writes over).
    #[test]
    fn a_splice_in_place_equals_a_copy_into_a_new_list() {
        let splice = |at, old, new| Splice { at, old, new };
        let fixed = [
            vec![splice(2, 1, 3), splice(5, 1, 1)],
            vec![splice(2, 1, 3), splice(5, 1, 0), splice(9, 0, 2)],
            vec![splice(1, 3, 0), splice(6, 0, 3), splice(8, 2, 1)],
            vec![splice(0, 0, 4)],
            vec![splice(0, 4, 0)],
            vec![splice(3, 1, 2), splice(4, 1, 2), splice(5, 1, 2)],
        ];
        for splices in &fixed {
            check(splices, 16);
        }
        let mut rng = Rng(0x0771_4a5f_1ce0_0001);
        for _ in 0..5_000 {
            let len = 1 + rng.below(24);
            let splices = random_splices(&mut rng, len);
            check(&splices, len);
        }
    }
}

//! Seven-value run-state machine, IO-thread stop handshake, app-loop slots,
//! window visibility bitmask and lock-free statistics (MT-D5 §2.3, §2.4, §2.8).
//!
//! Compiled directly into `tests/loom_audio.rs` against loom so every model
//! verifies the exact shipped atomic protocol.

use kui_types::sound::{SoundBank, Source};

use crate::ring::{CmdKind, Command, FEEL_SHED_OCCUPANCY, Ring};
use crate::sync::{
    AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, CachePadded, OnceLock, Ordering, Thread,
    atomic_fetch_max_u64, fence,
};

/// Maximum sound banks that may be loaded simultaneously (MT-D5 §2.3, §2.9).
pub(crate) const MAX_BANKS: usize = 16;

/// Number of app-scoped loop slots (MT-D5 §2.8).
pub(crate) const APP_LOOP_SLOTS: usize = 4;

/// Dedicated fifth loop slot reserved for `Scope::Always` (MT-D5 §2.8).
pub(crate) const ALWAYS_LOOP_SLOT: usize = 4;

const SLOT_BITS: u32 = 3;
const SLOT_MASK: u32 = (1 << SLOT_BITS) - 1;
const GEN_MASK: u32 = (1 << (32 - SLOT_BITS)) - 1;

/// Outcome of a non-blocking send on [`crate::SoundTx`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// Accepted into the command ring.
    Queued,
    /// Command ring was full (or a non-running feel cue was shed to preserve
    /// alert headroom).
    Full,
    /// Loop slot limit reached (4 live app loops, or 1 live `Scope::Always`
    /// loop).
    Busy,
    /// Sound's bank is not loaded.
    Unknown,
    /// Output is unavailable (`NoOutput`: no device, or a start that failed;
    /// it is retried while something live is wanted and a few times
    /// otherwise, then waits for a device change or a live want) or
    /// [`crate::Audio`] was dropped (`Closed`).
    NoOutput,
}

/// Lifetime scope of a looping sound (MT-D5 §2.8).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Parked while no window is visible; resumes in phase when exposed.
    App,
    /// Never parked: plays while every window is hidden, until the app stops
    /// it with `stop_loop` or `stop_loops(Scope::Always)`. At most one is live
    /// at a time, in a slot and a voice of its own (MT-D5 §2.8, D12).
    ///
    /// While one is live the output keeps running and the process holds off
    /// idle sleep (`kAudioHardwarePropertySleepingIsAllowed` is 0). kui-audio
    /// writes the property at a start, at a stop, and at a running wake whose
    /// wanted value differs from its last write that landed, so a 1 another
    /// part of the process writes while the loop plays stays until the
    /// output stops or restarts ([`crate::Audio`]: one per process). Dropping
    /// its `LoopId` does not stop it: an app that opens `Audio` itself calls
    /// `stop_loops(Scope::Always)` right after its run loop returns, before it
    /// saves.
    Always,
}

/// Handle identifying a live loop slot (`0..=3` for `App`, `4` for `Always`)
/// and its generation.
///
/// A stale `LoopId` (whose slot was stopped or reused) stops nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LoopId(u32);

impl LoopId {
    #[inline]
    pub(crate) const fn new(slot: u8, generation: u32) -> Self {
        Self(((generation & GEN_MASK) << SLOT_BITS) | (slot as u32 & SLOT_MASK))
    }

    #[inline]
    pub(crate) const fn slot(self) -> usize {
        (self.0 & SLOT_MASK) as usize
    }

    #[inline]
    pub(crate) const fn is_always(self) -> bool {
        self.slot() == ALWAYS_LOOP_SLOT
    }

    #[inline]
    pub(crate) const fn generation(self) -> u32 {
        self.0 >> SLOT_BITS
    }

    #[inline]
    pub(crate) const fn to_raw(self) -> u32 {
        self.0
    }

    #[inline]
    pub(crate) const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }
}

/// Seven-value output lifecycle state (MT-D5 §2.4).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    /// Output unit is stopped and idle.
    Stopped = 0,
    /// Control thread is starting (or restarting) the output unit.
    Starting = 1,
    /// Output unit is running and callbacks drain the ring.
    Running = 2,
    /// Control thread requested an idle stop; waiting for the IO callback to
    /// acknowledge `Quiesced` or reclaim `Running`.
    Stopping = 3,
    /// IO callback confirmed no live/pending voice and an empty ring; stops
    /// draining until the control thread either stops or abandons back to
    /// `Running`.
    Quiesced = 4,
    /// No output device is available.
    NoOutput = 5,
    /// Final state written by `Audio::drop`; no transition replaces it.
    Closed = 6,
}

impl RunState {
    #[inline]
    pub(crate) const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Stopped,
            1 => Self::Starting,
            2 => Self::Running,
            3 => Self::Stopping,
            4 => Self::Quiesced,
            5 => Self::NoOutput,
            _ => Self::Closed,
        }
    }
}

/// Snapshot of cached output latency terms in nanoseconds (MT-D5 §2.5, §5
/// AU-1c test 9).
///
/// `out_latency_ns = device_ns + stream_ns + unit_ns`. `safety_offset_ns` is
/// reported separately for diagnostics and intentionally excluded from
/// `out_latency_ns` because CoreAudio's IO timestamp `mHostTime` is already
/// the time at which the first frame passes to the hardware.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutputLatency {
    pub device_ns: u64,
    pub stream_ns: u64,
    pub unit_ns: u64,
    pub safety_offset_ns: u64,
    pub out_latency_ns: u64,
    pub buffer_frames: u32,
    pub sample_rate: u32,
}

/// Snapshot of relaxed diagnostic counters for [`crate::Audio::stats`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioStats {
    pub queued: u64,
    pub full: u64,
    pub feel_shed: u64,
    pub unknown: u64,
    pub unknown_at_io: u64,
    pub no_output: u64,
    /// Staged cue lateness count, indexed by `Source as usize`.
    pub late_frame: [u64; 2],
    /// Staged cue max lateness in ns, indexed by `Source as usize`.
    pub late_frame_ns_max: [u64; 2],
    /// `play_at` lateness count (never incremented by `play` or `cue_at_ns`).
    pub late_at: u64,
    /// `play_at` max lateness in ns.
    pub late_at_ns_max: u64,
    /// Callbacks/placements where `valid == false`.
    pub invalid_host_time: u64,
    pub stale: u64,
    pub too_far: u64,
    pub stolen: u64,
    pub refused_voice: u64,
    pub hard_cuts: u64,
    pub overloads: u64,
    pub starts: u64,
    pub stops: u64,
    pub stall_restarts: u64,
    pub cold_start_ns_max: u64,
    pub last_start_ns: u64,
    /// `Scope::Always` starts refused with `Sent::Busy` because one is live.
    pub always_refused: u64,
    /// `Scope::Always` loops dropped at the IO thread because their bank is
    /// gone: a start whose bank was unloaded before the drain (also counted in
    /// `unknown_at_io`), or a playing loop whose bank is missing from the
    /// tables built for a new sample rate (also counted in `hard_cuts`). Each
    /// frees the slot, so the output can idle and a retry answers `Ok`.
    pub always_dropped: u64,
}

/// Relaxed atomic counters backing [`AudioStats`].
pub(crate) struct StatsAtomics {
    pub(crate) queued: AtomicU64,
    pub(crate) full: AtomicU64,
    pub(crate) feel_shed: AtomicU64,
    pub(crate) unknown: AtomicU64,
    pub(crate) unknown_at_io: AtomicU64,
    pub(crate) no_output: AtomicU64,
    pub(crate) late_frame: [AtomicU64; 2],
    pub(crate) late_frame_ns_max: [AtomicU64; 2],
    pub(crate) late_at: AtomicU64,
    pub(crate) late_at_ns_max: AtomicU64,
    pub(crate) invalid_host_time: AtomicU64,
    pub(crate) stale: AtomicU64,
    pub(crate) too_far: AtomicU64,
    pub(crate) stolen: AtomicU64,
    pub(crate) refused_voice: AtomicU64,
    pub(crate) hard_cuts: AtomicU64,
    pub(crate) overloads: AtomicU64,
    pub(crate) starts: AtomicU64,
    pub(crate) stops: AtomicU64,
    pub(crate) stall_restarts: AtomicU64,
    pub(crate) cold_start_ns_max: AtomicU64,
    pub(crate) last_start_ns: AtomicU64,
    pub(crate) always_refused: AtomicU64,
    pub(crate) always_dropped: AtomicU64,
}

impl StatsAtomics {
    pub(crate) fn new() -> Self {
        Self {
            queued: AtomicU64::new(0),
            full: AtomicU64::new(0),
            feel_shed: AtomicU64::new(0),
            unknown: AtomicU64::new(0),
            unknown_at_io: AtomicU64::new(0),
            no_output: AtomicU64::new(0),
            late_frame: [AtomicU64::new(0), AtomicU64::new(0)],
            late_frame_ns_max: [AtomicU64::new(0), AtomicU64::new(0)],
            late_at: AtomicU64::new(0),
            late_at_ns_max: AtomicU64::new(0),
            invalid_host_time: AtomicU64::new(0),
            stale: AtomicU64::new(0),
            too_far: AtomicU64::new(0),
            stolen: AtomicU64::new(0),
            refused_voice: AtomicU64::new(0),
            hard_cuts: AtomicU64::new(0),
            overloads: AtomicU64::new(0),
            starts: AtomicU64::new(0),
            stops: AtomicU64::new(0),
            stall_restarts: AtomicU64::new(0),
            cold_start_ns_max: AtomicU64::new(0),
            last_start_ns: AtomicU64::new(0),
            always_refused: AtomicU64::new(0),
            always_dropped: AtomicU64::new(0),
        }
    }

    pub(crate) fn snapshot(&self) -> AudioStats {
        AudioStats {
            queued: self.queued.load(Ordering::Relaxed),
            full: self.full.load(Ordering::Relaxed),
            feel_shed: self.feel_shed.load(Ordering::Relaxed),
            unknown: self.unknown.load(Ordering::Relaxed),
            unknown_at_io: self.unknown_at_io.load(Ordering::Relaxed),
            no_output: self.no_output.load(Ordering::Relaxed),
            late_frame: [
                self.late_frame[0].load(Ordering::Relaxed),
                self.late_frame[1].load(Ordering::Relaxed),
            ],
            late_frame_ns_max: [
                self.late_frame_ns_max[0].load(Ordering::Relaxed),
                self.late_frame_ns_max[1].load(Ordering::Relaxed),
            ],
            late_at: self.late_at.load(Ordering::Relaxed),
            late_at_ns_max: self.late_at_ns_max.load(Ordering::Relaxed),
            invalid_host_time: self.invalid_host_time.load(Ordering::Relaxed),
            stale: self.stale.load(Ordering::Relaxed),
            too_far: self.too_far.load(Ordering::Relaxed),
            stolen: self.stolen.load(Ordering::Relaxed),
            refused_voice: self.refused_voice.load(Ordering::Relaxed),
            hard_cuts: self.hard_cuts.load(Ordering::Relaxed),
            overloads: self.overloads.load(Ordering::Relaxed),
            starts: self.starts.load(Ordering::Relaxed),
            stops: self.stops.load(Ordering::Relaxed),
            stall_restarts: self.stall_restarts.load(Ordering::Relaxed),
            cold_start_ns_max: self.cold_start_ns_max.load(Ordering::Relaxed),
            last_start_ns: self.last_start_ns.load(Ordering::Relaxed),
            always_refused: self.always_refused.load(Ordering::Relaxed),
            always_dropped: self.always_dropped.load(Ordering::Relaxed),
        }
    }

    #[inline]
    pub(crate) fn record_late_frame(&self, source: Source, late_ns: u64) {
        let idx = source as usize;
        self.late_frame[idx].fetch_add(1, Ordering::Relaxed);
        atomic_fetch_max_u64(&self.late_frame_ns_max[idx], late_ns);
    }

    #[inline]
    pub(crate) fn record_late_at(&self, late_ns: u64) {
        self.late_at.fetch_add(1, Ordering::Relaxed);
        atomic_fetch_max_u64(&self.late_at_ns_max, late_ns);
    }

    #[inline]
    pub(crate) fn record_start_ns(&self, ns: u64) {
        self.last_start_ns.store(ns, Ordering::Relaxed);
        atomic_fetch_max_u64(&self.cold_start_ns_max, ns);
    }
}

/// Decision returned to the IO callback at the top of each render buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IoAction {
    /// Drain up to 64 commands and mix live voices.
    DrainAndMix,
    /// `Closed`: drain nothing, mix already-live voices until the drop path
    /// stops the unit.
    MixOnlyClosed,
    /// `Quiesced`, `Stopped` or `NoOutput`: drain nothing and output silence.
    Silence,
}

/// Outcome of a control-thread start or stop initiation attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlStep {
    /// Transition succeeded into the expected active state.
    Ok,
    /// State is `Closed`; take the drop path immediately.
    Drop,
    /// State changed concurrently; re-read in the outer loop.
    Retry,
}

/// Outcome of polling `Stopping` on the control thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopOutcome {
    /// Still `Stopping` and deadline has not elapsed; keep waiting.
    WaitMore,
    /// Stop was abandoned (IO reclaimed `Running`, deadline aborted back to
    /// `Running`, or `wanted` became true on `Quiesced`).
    Aborted,
    /// Output stopped and state is `Stopped` with `!wanted`.
    Stopped,
    /// Output stopped and state is `Stopped`, then post-stop check saw `wanted`.
    RestartWanted,
    /// State became `Closed`; take the drop path immediately.
    Drop,
}

/// Outcome of handling a device return from `NoOutput`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeviceReturnOutcome {
    /// Transitioned `NoOutput -> Stopped` and `wanted` holds: start the unit.
    StartWanted,
    /// Transitioned `NoOutput -> Stopped` and nothing is wanted.
    Stopped,
    /// State was not `NoOutput` (already running/stopped).
    Unchanged,
    /// State is `Closed`; take the drop path immediately.
    Drop,
}

/// Lock-free state shared across producer threads, the IO callback and the
/// control thread.
pub(crate) struct Protocol {
    pub(crate) run_state: CachePadded<AtomicU8>,
    pub(crate) ring: Ring,
    pub(crate) visible_mask: CachePadded<AtomicU64>,
    pub(crate) slot_allocated: AtomicU64,
    pub(crate) resume_at_ns: AtomicU64,
    /// Packed `(generation << 1) | live_bit` for the 4 app-scoped loops.
    pub(crate) app_loops: [AtomicU32; APP_LOOP_SLOTS],
    /// Packed `(generation << 1) | live_bit` for the 5th `Scope::Always` loop
    /// slot (MT-D5 §2.8).
    pub(crate) always_loop: AtomicU32,
    #[cfg(all(loom, loom_mutant = "audio_loops_separate_count"))]
    pub(crate) buggy_loop_count: AtomicU32,
    pub(crate) hold_warm: CachePadded<AtomicBool>,
    pub(crate) io_active: CachePadded<AtomicBool>,
    pub(crate) io_activity_seq: AtomicU64,
    pub(crate) last_entry_ns: AtomicU64,
    pub(crate) last_active_ns: AtomicU64,
    pub(crate) start_epoch: AtomicU64,
    pub(crate) control_wakes: AtomicU64,
    pub(crate) control_thread: OnceLock<Thread>,
    pub(crate) gain_bits: [AtomicU32; 2],
    pub(crate) muted: [AtomicBool; 2],
    pub(crate) ui_sound_enabled: AtomicBool,
    pub(crate) caller_banks: [AtomicPtr<SoundBank>; MAX_BANKS],
    pub(crate) stats: StatsAtomics,
}

impl Protocol {
    pub(crate) fn new(ring_capacity: u32, initial_state: RunState) -> Self {
        let one_bits = 1.0_f32.to_bits();
        Self {
            run_state: CachePadded::new(AtomicU8::new(initial_state as u8)),
            ring: Ring::new(ring_capacity),
            visible_mask: CachePadded::new(AtomicU64::new(0)),
            slot_allocated: AtomicU64::new(0),
            resume_at_ns: AtomicU64::new(0),
            app_loops: std::array::from_fn(|_| AtomicU32::new(0)),
            always_loop: AtomicU32::new(0),
            #[cfg(all(loom, loom_mutant = "audio_loops_separate_count"))]
            buggy_loop_count: AtomicU32::new(0),
            hold_warm: CachePadded::new(AtomicBool::new(false)),
            io_active: CachePadded::new(AtomicBool::new(false)),
            io_activity_seq: AtomicU64::new(0),
            last_entry_ns: AtomicU64::new(0),
            last_active_ns: AtomicU64::new(0),
            start_epoch: AtomicU64::new(0),
            control_wakes: AtomicU64::new(0),
            control_thread: OnceLock::new(),
            gain_bits: [AtomicU32::new(one_bits), AtomicU32::new(one_bits)],
            muted: [AtomicBool::new(false), AtomicBool::new(false)],
            ui_sound_enabled: AtomicBool::new(true),
            caller_banks: std::array::from_fn(|_| AtomicPtr::new(core::ptr::null_mut())),
            stats: StatsAtomics::new(),
        }
    }

    #[inline]
    pub(crate) fn load_state(&self) -> RunState {
        RunState::from_u8(self.run_state.0.load(Ordering::Acquire))
    }

    #[inline]
    pub(crate) fn cas_state(&self, from: RunState, to: RunState) -> Result<(), RunState> {
        self.run_state
            .0
            .compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(RunState::from_u8)
    }

    #[inline]
    pub(crate) fn register_control_thread(&self, thread: Thread) {
        let _ = self.control_thread.set(thread);
    }

    #[inline]
    pub(crate) fn unpark_control(&self) {
        if let Some(thread) = self.control_thread.get() {
            thread.unpark();
        }
    }

    /// Scans the 16-entry callers' bank table by static address.
    #[inline]
    pub(crate) fn find_bank_index(&self, bank: &'static SoundBank) -> Option<u8> {
        let target = core::ptr::from_ref(bank);
        for (i, slot) in self.caller_banks.iter().enumerate() {
            if slot.load(Ordering::Acquire).cast_const() == target {
                return Some(i as u8);
            }
        }
        None
    }

    /// Four relaxed/acquire loads over the app loop slots (no separate count,
    /// MT-D5 §2.8).
    #[inline]
    pub(crate) fn any_app_loop_live(&self) -> bool {
        #[cfg(all(loom, loom_mutant = "audio_loops_separate_count"))]
        {
            return self.buggy_loop_count.load(Ordering::Acquire) > 0;
        }
        #[cfg(not(all(loom, loom_mutant = "audio_loops_separate_count")))]
        {
            for slot in &self.app_loops {
                if (slot.load(Ordering::Acquire) & 1) != 0 {
                    return true;
                }
            }
            false
        }
    }

    /// Whether the dedicated `Scope::Always` loop slot is currently live
    /// (`always_live`, MT-D5 §2.4, §2.8).
    #[inline]
    pub(crate) fn is_always_live(&self) -> bool {
        (self.always_loop.load(Ordering::Acquire) & 1) != 0
    }

    /// Whether the loop slot named by `id` (App `0..=3` or Always `4`) is still
    /// live at `id`'s generation.
    #[inline]
    pub(crate) fn is_loop_live(&self, id: LoopId) -> bool {
        let slot = if id.is_always() {
            &self.always_loop
        } else {
            let Some(slot) = self.app_loops.get(id.slot()) else {
                return false;
            };
            slot
        };
        let val = slot.load(Ordering::Acquire);
        (val & 1) != 0 && (val >> 1) == id.generation()
    }

    #[inline]
    pub(crate) fn loops_wanted(&self) -> bool {
        self.visible_mask.0.load(Ordering::Acquire) != 0 && self.any_app_loop_live()
    }

    /// The terms of [`Self::wanted`] that keep sounding: visible app loops,
    /// `always_live` or `hold_warm`. A failed start is retried only for these
    /// (F-768): a stop pushes nothing, so a stopped loop's start can wait in
    /// the ring while no device drains it.
    #[inline]
    pub(crate) fn live_wanted(&self) -> bool {
        self.loops_wanted() || self.is_always_live() || self.hold_warm.0.load(Ordering::Acquire)
    }

    /// The start check (MT-D5 §2.4): ring non-empty, visible app loops,
    /// `always_live`, or `hold_warm`.
    #[inline]
    pub(crate) fn wanted(&self) -> bool {
        if cfg!(all(loom, loom_mutant = "audio_wanted_ring_only")) {
            return self.ring.has_published();
        }
        self.ring.has_published()
            || self.loops_wanted()
            || self.is_always_live()
            || self.hold_warm.0.load(Ordering::Acquire)
    }

    /// Whether idle stop may begin while `Running` (no active IO voices, empty
    /// ring, no wanted loops, `hold_warm` off).
    #[inline]
    pub(crate) fn is_idle_for_stop(&self) -> bool {
        !self.io_active.0.load(Ordering::Acquire) && !self.wanted()
    }

    /// Producer push path for `Play` and `Warm` commands (MT-D5 §2.4).
    #[inline]
    pub(crate) fn push_command(&self, cmd: Command) -> Sent {
        let st = self.load_state();
        self.push_command_with_state(st, cmd)
    }

    /// Producer push path when the caller already loaded the initial `RunState`.
    #[inline]
    pub(crate) fn push_command_with_state(&self, st: RunState, cmd: Command) -> Sent {
        if matches!(st, RunState::NoOutput | RunState::Closed) {
            self.stats.no_output.fetch_add(1, Ordering::Relaxed);
            return Sent::NoOutput;
        }
        if st != RunState::Running
            && cmd.kind() == CmdKind::Play
            && cmd.source() == Source::Feel
            && self.ring.occupancy() >= FEEL_SHED_OCCUPANCY
        {
            self.stats.feel_shed.fetch_add(1, Ordering::Relaxed);
            return Sent::Full;
        }
        if self.ring.push(cmd).is_err() {
            self.stats.full.fetch_add(1, Ordering::Relaxed);
            return Sent::Full;
        }
        if !cfg!(all(loom, loom_mutant = "audio_producer_no_fence")) {
            fence(Ordering::SeqCst);
        }
        let post = self.load_state();
        if post == RunState::Closed {
            return Sent::NoOutput;
        }
        if post != RunState::Running {
            self.unpark_control();
        }
        self.stats.queued.fetch_add(1, Ordering::Relaxed);
        Sent::Queued
    }

    /// Claims one of the 4 app loop slots by CAS.
    pub(crate) fn claim_app_loop_slot(&self) -> Option<LoopId> {
        for (i, slot) in self.app_loops.iter().enumerate() {
            let mut cur = slot.load(Ordering::Acquire);
            while (cur & 1) == 0 {
                let next = cur | 1;
                match slot.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => {
                        #[cfg(all(loom, loom_mutant = "audio_loops_separate_count"))]
                        self.buggy_loop_count.fetch_add(1, Ordering::AcqRel);
                        return Some(LoopId::new(i as u8, cur >> 1));
                    }
                    Err(actual) => cur = actual,
                }
            }
        }
        None
    }

    /// Claims the dedicated 5th `Scope::Always` loop slot with one CAS from
    /// `(g, clear)` to `(g, live)` (MT-D5 §2.8).
    pub(crate) fn claim_always_loop_slot(&self) -> Option<LoopId> {
        let mut cur = self.always_loop.load(Ordering::Acquire);
        while (cur & 1) == 0 {
            let next = cur | 1;
            match self.always_loop.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(LoopId::new(ALWAYS_LOOP_SLOT as u8, cur >> 1)),
                Err(actual) => cur = actual,
            }
        }
        None
    }

    /// Claims the `Scope::Always` slot and executes the `SeqCst` fence required
    /// before bank scan and ring push so any control start check whose fence
    /// follows the claim sees `always_live == true` even while the push is
    /// unpublished (MT-D5 §2.4, §2.8).
    pub(crate) fn claim_and_fence_always_loop(&self) -> Result<LoopId, Sent> {
        let Some(id) = self.claim_always_loop_slot() else {
            self.stats.always_refused.fetch_add(1, Ordering::Relaxed);
            return Err(Sent::Busy);
        };
        fence(Ordering::SeqCst);
        Ok(id)
    }

    /// Pushes a claimed `Scope::Always` loop command into the ring, releasing
    /// the claim via CAS if the ring is `Full` or state became `Closed`. Does
    /// not unpark when state reads `Running` (MT-D5 §2.4, §2.8); in
    /// `NoOutput` it does, so a start that failed on a device still present
    /// is retried (F-768).
    pub(crate) fn push_always_loop_claimed(
        &self,
        id: LoopId,
        bank_addr: u64,
        clip_slot: u16,
        bank_index: u8,
    ) -> Result<LoopId, Sent> {
        let cmd = Command::start_loop(bank_addr, clip_slot, bank_index, id.to_raw());
        if self.ring.push(cmd).is_err() {
            self.release_loop_slot(id);
            self.stats.full.fetch_add(1, Ordering::Relaxed);
            return Err(Sent::Full);
        }
        if !cfg!(all(loom, loom_mutant = "audio_producer_no_fence")) {
            fence(Ordering::SeqCst);
        }
        let post = self.load_state();
        if post == RunState::Closed {
            self.release_loop_slot(id);
            return Err(Sent::NoOutput);
        }
        if post != RunState::Running {
            self.unpark_control();
        }
        self.stats.queued.fetch_add(1, Ordering::Relaxed);
        Ok(id)
    }

    /// Releases a claimed loop slot (`App` `0..=3` or `Always` `4`) from
    /// `(gen, live)` to `(gen + 1, clear)` with one CAS (MT-D5 §2.8).
    #[inline]
    pub(crate) fn release_loop_slot(&self, id: LoopId) {
        let generation = id.generation();
        let expected = (generation << 1) | 1;
        let next = (generation.wrapping_add(1) & GEN_MASK) << 1;
        if id.is_always() {
            let _ = self.always_loop.compare_exchange(
                expected,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            return;
        }
        let Some(slot) = self.app_loops.get(id.slot()) else {
            return;
        };
        let res = slot.compare_exchange(expected, next, Ordering::AcqRel, Ordering::Relaxed);
        #[cfg(all(loom, loom_mutant = "audio_loops_separate_count"))]
        if res.is_ok() {
            self.buggy_loop_count.fetch_sub(1, Ordering::AcqRel);
        }
        #[cfg(not(all(loom, loom_mutant = "audio_loops_separate_count")))]
        let _ = res;
    }

    /// Producer path for `start_loop(..., Scope::App)` once the initial state
    /// and bank index have been checked.
    pub(crate) fn start_app_loop_with_state(
        &self,
        st: RunState,
        bank_addr: u64,
        clip_slot: u16,
        bank_index: u8,
    ) -> Result<LoopId, Sent> {
        if matches!(st, RunState::NoOutput | RunState::Closed) {
            self.stats.no_output.fetch_add(1, Ordering::Relaxed);
            return Err(Sent::NoOutput);
        }
        let Some(id) = self.claim_app_loop_slot() else {
            return Err(Sent::Busy);
        };
        let cmd = Command::start_loop(bank_addr, clip_slot, bank_index, id.to_raw());
        let Ok(pos) = self.ring.push(cmd) else {
            self.release_loop_slot(id);
            self.stats.full.fetch_add(1, Ordering::Relaxed);
            return Err(Sent::Full);
        };
        if !cfg!(all(loom, loom_mutant = "audio_producer_no_fence")) {
            fence(Ordering::SeqCst);
        }
        let post = self.load_state();
        if post == RunState::Closed {
            self.release_loop_slot(id);
            return Err(Sent::NoOutput);
        }
        let tail_beyond = if cfg!(all(loom, loom_mutant = "audio_loop_no_tail_beyond")) {
            false
        } else {
            self.ring.has_tail_beyond(pos)
        };
        if (self.visible_mask.0.load(Ordering::Acquire) != 0 || tail_beyond)
            && post != RunState::Running
        {
            self.unpark_control();
        }
        self.stats.queued.fetch_add(1, Ordering::Relaxed);
        Ok(id)
    }

    /// Stops every currently live app-scoped loop without needing their ids.
    pub(crate) fn stop_all_app_loops(&self) {
        for slot in &self.app_loops {
            let mut cur = slot.load(Ordering::Acquire);
            while (cur & 1) != 0 {
                let generation = cur >> 1;
                let next = (generation.wrapping_add(1) & GEN_MASK) << 1;
                match slot.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => break,
                    Err(actual) => cur = actual,
                }
            }
        }
        #[cfg(all(loom, loom_mutant = "audio_loops_separate_count"))]
        self.buggy_loop_count.store(0, Ordering::Release);
    }

    /// Stops the live `Scope::Always` loop (if any) without needing its id,
    /// bumping its generation and clearing its live bit in one CAS (MT-D5 §2.8).
    pub(crate) fn stop_all_always_loops(&self) {
        let mut cur = self.always_loop.load(Ordering::Acquire);
        while (cur & 1) != 0 {
            let generation = cur >> 1;
            let next = (generation.wrapping_add(1) & GEN_MASK) << 1;
            match self.always_loop.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Allocates one of 64 window visibility bits.
    pub(crate) fn alloc_window_bit(&self) -> Option<u8> {
        let mut cur = self.slot_allocated.load(Ordering::Acquire);
        loop {
            let bit = (!cur).trailing_zeros();
            if bit >= 64 {
                return None;
            }
            let next = cur | (1u64 << bit);
            match self.slot_allocated.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(bit as u8),
                Err(actual) => cur = actual,
            }
        }
    }

    /// Marks window `bit` visible at `at_ns`; wakes a non-running output only
    /// when the mask transitions from empty to non-empty with a live app loop.
    pub(crate) fn set_window_visible(&self, bit: u8, at_ns: u64) {
        self.resume_at_ns.store(at_ns, Ordering::Release);
        let prev = self.visible_mask.0.fetch_or(1u64 << bit, Ordering::AcqRel);
        if prev == 0 {
            fence(Ordering::SeqCst);
            if self.any_app_loop_live() {
                let st = self.load_state();
                // `NoOutput` too: a start that failed on a device still
                // present is retried for a live loop (F-768).
                if !matches!(st, RunState::Running | RunState::Closed) {
                    self.unpark_control();
                }
            }
        }
    }

    /// Marks window `bit` hidden; infallible and never wakes.
    #[inline]
    pub(crate) fn set_window_hidden(&self, bit: u8) {
        self.visible_mask
            .0
            .fetch_and(!(1u64 << bit), Ordering::AcqRel);
    }

    /// Clears window `bit` from both visibility and allocation masks on drop.
    #[inline]
    pub(crate) fn free_window_bit(&self, bit: u8) {
        let mask = !(1u64 << bit);
        self.visible_mask.0.fetch_and(mask, Ordering::AcqRel);
        self.slot_allocated.fetch_and(mask, Ordering::Release);
    }

    /// Sets process-wide `hold_warm`; `true` wakes a stopped or stopping
    /// output, and a `NoOutput` one so a failed start is retried (F-768).
    pub(crate) fn set_hold_warm(&self, warm: bool) {
        self.hold_warm.0.store(warm, Ordering::Release);
        if warm {
            fence(Ordering::SeqCst);
            let st = self.load_state();
            if !matches!(st, RunState::Running | RunState::Closed) {
                self.unpark_control();
            }
        }
    }

    /// IO callback entry state gate (MT-D5 §2.4).
    ///
    /// Lock-free, allocation-free, syscall-free (never calls `unpark`).
    pub(crate) fn io_enter_callback(&self, has_live_or_pending_voice: bool) -> IoAction {
        loop {
            match self.load_state() {
                RunState::Running | RunState::Starting => return IoAction::DrainAndMix,
                RunState::Stopping => {
                    fence(Ordering::SeqCst);
                    let has_work = has_live_or_pending_voice || self.ring.has_published();
                    if has_work {
                        if self
                            .cas_state(RunState::Stopping, RunState::Running)
                            .is_ok()
                        {
                            return IoAction::DrainAndMix;
                        }
                    } else if cfg!(all(loom, loom_mutant = "audio_io_plain_quiesced")) {
                        self.run_state
                            .0
                            .store(RunState::Quiesced as u8, Ordering::Release);
                        return if cfg!(all(loom, loom_mutant = "audio_io_drains_after_quiesced")) {
                            IoAction::DrainAndMix
                        } else {
                            IoAction::Silence
                        };
                    } else if self
                        .cas_state(RunState::Stopping, RunState::Quiesced)
                        .is_ok()
                    {
                        return if cfg!(all(loom, loom_mutant = "audio_io_drains_after_quiesced")) {
                            IoAction::DrainAndMix
                        } else {
                            IoAction::Silence
                        };
                    }
                }
                RunState::Quiesced => {
                    return if cfg!(all(loom, loom_mutant = "audio_io_drains_after_quiesced")) {
                        IoAction::DrainAndMix
                    } else {
                        IoAction::Silence
                    };
                }
                RunState::Stopped | RunState::NoOutput => return IoAction::Silence,
                RunState::Closed => return IoAction::MixOnlyClosed,
            }
        }
    }

    /// Control thread: transition `Stopped -> Starting -> Running`.
    pub(crate) fn control_start(
        &self,
        started: &mut bool,
        start_unit: impl FnOnce() -> Result<(), ()>,
    ) -> ControlStep {
        match self.cas_state(RunState::Stopped, RunState::Starting) {
            Ok(()) => {}
            Err(RunState::Closed) => return ControlStep::Drop,
            Err(_) => return ControlStep::Retry,
        }
        self.start_epoch.fetch_add(1, Ordering::Release);
        if start_unit().is_err() {
            return match self.cas_state(RunState::Starting, RunState::NoOutput) {
                Err(RunState::Closed) => ControlStep::Drop,
                _ => ControlStep::Retry,
            };
        }
        *started = true;
        self.stats.starts.fetch_add(1, Ordering::Relaxed);
        if cfg!(all(loom, loom_mutant = "audio_start_plain_running")) {
            self.run_state
                .0
                .store(RunState::Running as u8, Ordering::Release);
            return ControlStep::Ok;
        }
        match self.cas_state(RunState::Starting, RunState::Running) {
            Ok(()) => ControlStep::Ok,
            Err(RunState::Closed) => ControlStep::Drop,
            Err(_) => ControlStep::Retry,
        }
    }

    /// Control thread: initiate idle stop `Running -> Stopping`.
    pub(crate) fn control_begin_stop(&self) -> ControlStep {
        match self.cas_state(RunState::Running, RunState::Stopping) {
            Ok(()) => ControlStep::Ok,
            Err(RunState::Closed) => ControlStep::Drop,
            Err(_) => ControlStep::Retry,
        }
    }

    /// Control thread: inspect state during the `Stopping` wait (or at its
    /// deadline) and finish/abort the stop.
    pub(crate) fn control_poll_stopping(
        &self,
        at_deadline: bool,
        started: &mut bool,
        stop_unit: impl FnOnce(),
    ) -> StopOutcome {
        if cfg!(all(loom, loom_mutant = "audio_stop_no_reread")) && !at_deadline {
            stop_unit();
            *started = false;
            self.stats.stops.fetch_add(1, Ordering::Relaxed);
            self.run_state
                .0
                .store(RunState::Stopped as u8, Ordering::Release);
            return StopOutcome::Stopped;
        }
        match self.load_state() {
            RunState::Closed => StopOutcome::Drop,
            RunState::Running => StopOutcome::Aborted,
            RunState::Quiesced => self.control_finish_quiesced(started, stop_unit),
            RunState::Stopping => {
                if !at_deadline {
                    return StopOutcome::WaitMore;
                }
                if cfg!(all(loom, loom_mutant = "audio_stop_deadline_no_cas")) {
                    stop_unit();
                    *started = false;
                    self.stats.stops.fetch_add(1, Ordering::Relaxed);
                    self.run_state
                        .0
                        .store(RunState::Stopped as u8, Ordering::Release);
                    return StopOutcome::Stopped;
                }
                match self.cas_state(RunState::Stopping, RunState::Running) {
                    Ok(()) | Err(RunState::Running) => StopOutcome::Aborted,
                    Err(RunState::Quiesced) => self.control_finish_quiesced(started, stop_unit),
                    Err(RunState::Closed) => StopOutcome::Drop,
                    Err(_) => StopOutcome::Aborted,
                }
            }
            _ => StopOutcome::Aborted,
        }
    }

    fn control_finish_quiesced(&self, started: &mut bool, stop_unit: impl FnOnce()) -> StopOutcome {
        fence(Ordering::SeqCst);
        if !cfg!(all(loom, loom_mutant = "audio_quiesced_always_stops")) && self.wanted() {
            return match self.cas_state(RunState::Quiesced, RunState::Running) {
                Ok(()) => StopOutcome::Aborted,
                Err(RunState::Closed) => StopOutcome::Drop,
                Err(_) => StopOutcome::Aborted,
            };
        }
        stop_unit();
        *started = false;
        self.stats.stops.fetch_add(1, Ordering::Relaxed);
        if cfg!(all(loom, loom_mutant = "audio_stop_plain_stopped")) {
            self.run_state
                .0
                .store(RunState::Stopped as u8, Ordering::Release);
        } else if self.cas_state(RunState::Quiesced, RunState::Stopped) == Err(RunState::Closed) {
            return StopOutcome::Drop;
        }
        if !cfg!(all(loom, loom_mutant = "audio_stop_no_fence_after_stopped")) {
            fence(Ordering::SeqCst);
        }
        if self.wanted() {
            StopOutcome::RestartWanted
        } else {
            StopOutcome::Stopped
        }
    }

    /// Control thread: handle a lost device (forced stop to `NoOutput`).
    pub(crate) fn control_device_lost(
        &self,
        started: &mut bool,
        stop_unit: impl FnOnce(),
    ) -> ControlStep {
        loop {
            let st = self.load_state();
            if st == RunState::Closed {
                return ControlStep::Drop;
            }
            if st == RunState::NoOutput {
                return ControlStep::Ok;
            }
            match self.cas_state(st, RunState::NoOutput) {
                Ok(()) => {
                    if *started {
                        stop_unit();
                        *started = false;
                        self.stats.stops.fetch_add(1, Ordering::Relaxed);
                    }
                    return ControlStep::Ok;
                }
                Err(RunState::Closed) => return ControlStep::Drop,
                Err(_) => {}
            }
        }
    }

    /// Control thread: handle a returning device (`NoOutput -> Stopped` + start
    /// check, MT-D5 §2.4).
    pub(crate) fn control_device_returned(&self) -> DeviceReturnOutcome {
        match self.cas_state(RunState::NoOutput, RunState::Stopped) {
            Ok(()) => {
                fence(Ordering::SeqCst);
                if self.wanted() {
                    DeviceReturnOutcome::StartWanted
                } else {
                    DeviceReturnOutcome::Stopped
                }
            }
            Err(RunState::Closed) => DeviceReturnOutcome::Drop,
            Err(_) => DeviceReturnOutcome::Unchanged,
        }
    }

    /// Control thread: begin a forced rate-change restart (`Running -> Starting`,
    /// MT-D5 §2.9).
    pub(crate) fn control_begin_rate_swap(&self) -> ControlStep {
        match self.cas_state(RunState::Running, RunState::Starting) {
            Ok(()) => ControlStep::Ok,
            Err(RunState::Closed) => ControlStep::Drop,
            Err(_) => ControlStep::Retry,
        }
    }

    /// Control thread: finish a forced rate-change restart (`Starting -> Running`).
    pub(crate) fn control_finish_rate_swap(&self) -> ControlStep {
        match self.cas_state(RunState::Starting, RunState::Running) {
            Ok(()) => ControlStep::Ok,
            Err(RunState::Closed) => ControlStep::Drop,
            Err(_) => ControlStep::Retry,
        }
    }

    /// Control thread: move `Starting -> NoOutput` if restart fails during a
    /// rate swap.
    pub(crate) fn control_rate_swap_failed(&self) -> ControlStep {
        match self.cas_state(RunState::Starting, RunState::NoOutput) {
            Ok(()) => ControlStep::Ok,
            Err(RunState::Closed) => ControlStep::Drop,
            Err(_) => ControlStep::Retry,
        }
    }

    /// Dropping thread: atomically swap `Closed` (`SeqCst`), fence, and unpark
    /// control. Using `swap` (an RMW) keeps `Closed` totally ordered with every
    /// CAS in the run-state modification order.
    pub(crate) fn drop_close(&self) {
        self.run_state
            .0
            .swap(RunState::Closed as u8, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        self.unpark_control();
    }

    /// Control thread: stop unit if started, dispose it, count leftover ring
    /// commands as `no_output`.
    pub(crate) fn control_drop_path(
        &self,
        started: &mut bool,
        stop_and_dispose: impl FnOnce(bool),
    ) {
        let was_started = *started;
        if was_started {
            *started = false;
            self.stats.stops.fetch_add(1, Ordering::Relaxed);
        }
        stop_and_dispose(was_started);
        let mut leftover = 0u64;
        while self.ring.pop().is_some() {
            leftover += 1;
        }
        if leftover > 0 {
            self.stats.no_output.fetch_add(leftover, Ordering::Relaxed);
        }
    }
}

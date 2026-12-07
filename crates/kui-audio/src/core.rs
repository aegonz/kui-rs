//! Platform-free audio IO core: command drain, stamp-domain placement, 32-voice
//! pool with per-source caps and stealing, 4 fade tails, app-scoped loops and
//! mixing (MT-D5 §2.4, §2.5, §2.8, §2.9).
//!
//! Runs on the audio IO thread (or `FakeOutput` in tests): zero locks, zero
//! heap allocations, zero panicking indexing/unwraps.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use core::sync::atomic::Ordering;

use kui_types::sound::Source;

use crate::Shared;
use crate::bank::{BankStore, BankTable, PcmBank, PcmClip};
use crate::mixer::{clamp, mix_add, mix_add_ramp};
use crate::ring::{CmdKind, Command, MAX_DRAIN_PER_CALLBACK};
use crate::state::{IoAction, LoopId};

/// Shared voice pool size (MT-D5 §2.9).
pub const MAX_VOICES: usize = 32;
/// Maximum simultaneous live feel voices inside the 32-voice pool.
pub const MAX_FEEL_VOICES: usize = 8;
/// Maximum simultaneous app-scoped loop voices inside the 32-voice pool.
pub const MAX_APP_LOOP_VOICES: usize = 4;
/// Fade-out tail slots for stopped/stolen voices.
pub const MAX_TAILS: usize = 4;
/// Ramp length in samples for stop, steal and loop resume.
pub const RAMP_SAMPLES: usize = 64;
/// Scheduling horizon: starts more than 1 s ahead are dropped (`too_far`).
pub const MAX_HORIZON_NS: u64 = 1_000_000_000;
/// Stale feel threshold: feel cues more than 150 ms before `buf_hw_ns` drop.
pub const STALE_FEEL_NS: u64 = 150_000_000;

/// Outcome of one audio IO render callback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderResult {
    /// True when no voice or fade tail mixed any samples into the output buffer
    /// (maps to `kAudioUnitRenderAction_OutputIsSilence` in AU-1c).
    pub is_silence: bool,
    /// Number of active/pending voices and fade tails remaining after this
    /// buffer (parked app loops are excluded).
    pub active_voices: u32,
    /// Number of commands drained from the ring in this callback.
    pub drained: usize,
}

/// Converts a non-negative nanosecond offset into frames, rounding up (`ceil`)
/// so a future cue never plays early and placement error stays in `[0, 1)`.
#[inline]
pub(crate) const fn ns_to_frames_ceil(delta_ns: u64, sample_rate: u32) -> usize {
    if delta_ns == 0 {
        return 0;
    }
    let num = (delta_ns as u128) * (sample_rate as u128);
    let frames = num.div_ceil(1_000_000_000);
    if frames > usize::MAX as u128 {
        usize::MAX
    } else {
        frames as usize
    }
}

/// Converts a nanosecond span into nearest whole frames for closed-form loop
/// phase `(t - origin) mod len`.
#[inline]
pub(crate) const fn ns_to_frames_round(delta_ns: u64, sample_rate: u32) -> u64 {
    let num = (delta_ns as u128) * (sample_rate as u128) + 500_000_000;
    let frames = num / 1_000_000_000;
    if frames > u64::MAX as u128 {
        u64::MAX
    } else {
        frames as u64
    }
}

#[derive(Clone, Copy)]
enum VoiceKind {
    OneShot,
    AppLoop {
        id: LoopId,
        origin_ns: u64,
        parked: bool,
    },
    /// Never-parked `Scope::Always` loop residing in its reserved voice slot
    /// outside the shared 32-voice pool (MT-D5 §2.8).
    AlwaysLoop {
        id: LoopId,
    },
}

#[derive(Clone, Copy)]
enum VoiceState {
    /// Scheduled beyond the current buffer; offset is recomputed from each
    /// buffer's own `audible_ns` (never decremented).
    Pending { start_at_ns: u64 },
    /// Actively mixing from `pos` in the clip; `start_offset` applies to the
    /// current buffer only and resets to 0 afterwards.
    Playing {
        pos: usize,
        fade_in_rem: u16,
        start_offset: usize,
    },
}

#[derive(Clone, Copy)]
struct Voice {
    table_ptr: *const BankTable,
    table_gen: u64,
    bank_addr: u64,
    bank_index: u8,
    clip_slot: u16,
    source: Source,
    birth: u64,
    kind: VoiceKind,
    state: VoiceState,
}

#[derive(Clone, Copy)]
struct FadeTail {
    table_ptr: *const BankTable,
    table_gen: u64,
    bank_addr: u64,
    bank_index: u8,
    clip_slot: u16,
    pos: usize,
    is_loop: bool,
    gain: f32,
    remaining: u16,
}

/// Platform-free audio IO core (32 shared voices, 1 reserved `Scope::Always`
/// voice, 4 fade tails, placement and mixer).
pub(crate) struct AudioCore {
    voices: [Option<Voice>; MAX_VOICES],
    always_voice: Option<Voice>,
    tails: [Option<FadeTail>; MAX_TAILS],
    next_birth: u64,
    sample_rate: u32,
    seen_start_epoch: u64,
    seen_rate_swap_epoch: u64,
    first_after_start: bool,
}

// SAFETY: `AudioCore` is owned exclusively by the single audio IO consumer
// (`FakeOutput` or CoreAudio's IO callback); the `*const BankTable` pointers
// inside `Voice`/`FadeTail` point to immutable `BankTable` allocations kept
// alive until the IO thread acknowledges past their `table_gen` or drops.
#[allow(unsafe_code)]
unsafe impl Send for AudioCore {}

impl AudioCore {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            voices: [None; MAX_VOICES],
            always_voice: None,
            tails: [None; MAX_TAILS],
            next_birth: 1,
            sample_rate: sample_rate.max(1),
            seen_start_epoch: 0,
            seen_rate_swap_epoch: 0,
            first_after_start: false,
        }
    }

    pub(crate) fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate.max(1);
    }

    /// Renders `frames` non-interleaved stereo samples for one IO callback.
    ///
    /// All timestamps are in `stamp_ns`'s domain (MT-D5 §2.5). Zero locks and
    /// zero heap allocations.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render(
        &mut self,
        shared: &Shared,
        entry_ns: u64,
        buf_hw_ns: u64,
        valid: bool,
        out_latency_ns: u64,
        frames: usize,
        left: &mut [f32],
        right: &mut [f32],
    ) -> RenderResult {
        let frames = frames.min(left.len()).min(right.len());
        let (Some(out_l), Some(out_r)) = (left.get_mut(..frames), right.get_mut(..frames)) else {
            return RenderResult {
                is_silence: true,
                active_voices: 0,
                drained: 0,
            };
        };
        out_l.fill(0.0);
        out_r.fill(0.0);

        let proto = &shared.protocol;
        proto.last_entry_ns.store(entry_ns, Ordering::Relaxed);

        let start_epoch = proto.start_epoch.load(Ordering::Acquire);
        if start_epoch != self.seen_start_epoch {
            self.seen_start_epoch = start_epoch;
            self.first_after_start = true;
        }

        let audible_ns = buf_hw_ns.saturating_add(out_latency_ns);
        let visible_now = proto.visible_mask.0.load(Ordering::Acquire) != 0;
        let feel_gain = effective_gain(proto, Source::Feel);
        let app_gain = effective_gain(proto, Source::App);

        // Sync stopped loops (both App and Always) and parked app loops before
        // deciding whether the IO thread still has live work for `Stopping`.
        self.sync_loops(shared, visible_now, app_gain);

        let has_work = self.has_live_or_pending_voice(visible_now);
        let action = proto.io_enter_callback(has_work);

        let (drained, cur_gen_opt) = match action {
            IoAction::Silence => {
                proto.io_active.0.store(false, Ordering::Release);
                shared.banks.record_io_kept_only(self.min_held_table_gen());
                return RenderResult {
                    is_silence: true,
                    active_voices: 0,
                    drained: 0,
                };
            }
            IoAction::DrainAndMix => {
                let mut cmds = [Command::EMPTY; MAX_DRAIN_PER_CALLBACK];
                let count = proto.ring.drain_into(&mut cmds);
                let io_table_ptr = shared.banks.load_io_table_ptr();
                // SAFETY: `io_table_ptr` was loaded on the active IO callback
                // and cannot be reclaimed until we acknowledge past its gen.
                #[allow(unsafe_code)]
                let cur_gen = unsafe { BankStore::table_generation(io_table_ptr) };

                let swap_epoch = shared.banks.rate_swap_epoch.load(Ordering::Acquire);
                if swap_epoch != self.seen_rate_swap_epoch {
                    self.seen_rate_swap_epoch = swap_epoch;
                    self.apply_rate_swap(shared, io_table_ptr, cur_gen);
                }

                if self.first_after_start {
                    self.first_after_start = false;
                    self.place_first_after_start(
                        shared,
                        io_table_ptr,
                        cur_gen,
                        cmds.get(..count).unwrap_or(&[]),
                        entry_ns,
                        buf_hw_ns,
                        valid,
                        audible_ns,
                        frames,
                        visible_now,
                        feel_gain,
                        app_gain,
                    );
                } else {
                    for &cmd in cmds.get(..count).unwrap_or(&[]) {
                        self.place_command(
                            shared,
                            io_table_ptr,
                            cur_gen,
                            cmd,
                            entry_ns,
                            buf_hw_ns,
                            valid,
                            audible_ns,
                            frames,
                            visible_now,
                            feel_gain,
                            app_gain,
                        );
                    }
                }
                (count, Some(cur_gen))
            }
            IoAction::MixOnlyClosed => (0, None),
        };

        // Wake pending one-shots and parked app loops whose start/resume falls
        // inside this buffer.
        self.prepare_buffer_voices(shared, buf_hw_ns, valid, audible_ns, frames, visible_now);

        let mixed = self.mix_all(shared, out_l, out_r, frames, feel_gain, app_gain);
        if mixed {
            clamp(out_l);
            clamp(out_r);
        }

        let min_held = self.min_held_table_gen();
        if let Some(cur_gen) = cur_gen_opt {
            shared.banks.record_io_ack(cur_gen, min_held);
        } else {
            shared.banks.record_io_kept_only(min_held);
        }

        let active_voices = self.count_live_or_pending_voices(visible_now);
        let active_now = active_voices > 0;
        proto.io_active.0.store(active_now, Ordering::Release);
        if drained > 0 || active_now || mixed {
            proto.last_active_ns.store(entry_ns, Ordering::Relaxed);
            proto.io_activity_seq.fetch_add(1, Ordering::Relaxed);
        }

        RenderResult {
            is_silence: !mixed,
            active_voices,
            drained,
        }
    }

    fn min_held_table_gen(&self) -> Option<u64> {
        let mut min_gen: Option<u64> = None;
        for voice in self.voices.iter().flatten() {
            min_gen = Some(min_gen.map_or(voice.table_gen, |m| m.min(voice.table_gen)));
        }
        if let Some(voice) = self.always_voice.as_ref() {
            min_gen = Some(min_gen.map_or(voice.table_gen, |m| m.min(voice.table_gen)));
        }
        for tail in self.tails.iter().flatten() {
            min_gen = Some(min_gen.map_or(tail.table_gen, |m| m.min(tail.table_gen)));
        }
        min_gen
    }

    /// Rebinds voices and scales playback positions after a forced rate-change
    /// swap (`MT-D5 §2.9`). Zero locks and zero heap allocations.
    fn apply_rate_swap(&mut self, shared: &Shared, new_table_ptr: *const BankTable, new_gen: u64) {
        let old_rate = self.sample_rate.max(1);
        let new_rate = shared
            .banks
            .active_sample_rate
            .load(Ordering::Acquire)
            .max(1);
        self.sample_rate = new_rate;

        let stats = &shared.protocol.stats;
        // Fade tails interrupted by the forced stop cannot continue smoothly
        // at the new rate; clear them and count hard cuts.
        for tail in &mut self.tails {
            if tail.take().is_some() {
                stats.hard_cuts.fetch_add(1, Ordering::Relaxed);
            }
        }

        for slot in self
            .voices
            .iter_mut()
            .chain(core::iter::once(&mut self.always_voice))
        {
            let Some(voice) = slot.as_mut() else {
                continue;
            };
            let Some((_bank, new_clip)) = lookup_in_table(
                new_table_ptr,
                voice.bank_index,
                voice.bank_addr,
                voice.clip_slot,
            ) else {
                // Bank was unloaded before the swap: drop the voice so it
                // releases the old table generation, counting hard_cuts if active.
                let was_audible = matches!(voice.state, VoiceState::Playing { .. })
                    && !matches!(voice.kind, VoiceKind::AppLoop { parked: true, .. });
                let dropped_always_id = match voice.kind {
                    VoiceKind::AlwaysLoop { id } => Some(id),
                    _ => None,
                };
                *slot = None;
                if was_audible {
                    stats.hard_cuts.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(id) = dropped_always_id {
                    shared.protocol.release_loop_slot(id);
                    stats.always_dropped.fetch_add(1, Ordering::Relaxed);
                }
                continue;
            };

            let clip_len = new_clip.len();
            voice.table_ptr = new_table_ptr;
            voice.table_gen = new_gen;

            if let VoiceState::Playing { pos, .. } = &mut voice.state {
                let scaled = ((*pos as u128).saturating_mul(u128::from(new_rate))
                    / u128::from(old_rate)) as usize;
                match voice.kind {
                    VoiceKind::AppLoop { .. } | VoiceKind::AlwaysLoop { .. } => {
                        *pos = if clip_len > 0 { scaled % clip_len } else { 0 };
                    }
                    VoiceKind::OneShot => {
                        if scaled < clip_len {
                            *pos = scaled;
                        } else {
                            *slot = None;
                            stats.hard_cuts.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
    }

    /// Frees the voices of stopped loops and parks app loops while no window is
    /// visible.
    ///
    /// A stopped loop that was audible in the previous callback fades over 64
    /// samples. On the first callback after the unit starts nothing was
    /// audible before it, so a loop stopped while the unit was not running
    /// (`NoOutput`, a stall, a stopped unit) is dropped without a tail: its
    /// fade would replay a sound the app ended earlier.
    fn sync_loops(&mut self, shared: &Shared, visible_now: bool, app_gain: f32) {
        let mut to_tail = [None; MAX_APP_LOOP_VOICES + 1];
        let mut tail_count = 0usize;
        let audible_before = !self.first_after_start;

        // The reserved `Scope::Always` voice is queued first, so it gets a
        // tail before the app loops when the four tails run short. It never
        // parks on `!visible_now`; it only leaves its slot when its generation
        // is no longer live, which frees `always_voice` before this callback
        // drains (a restart drained now finds the reserved voice free).
        if let Some(voice) = self.always_voice
            && let VoiceKind::AlwaysLoop { id } = voice.kind
            && !shared.protocol.is_loop_live(id)
        {
            self.always_voice = None;
            if audible_before && let Some(dst) = to_tail.get_mut(tail_count) {
                *dst = Some(voice);
                tail_count += 1;
            }
        }

        for slot in &mut self.voices {
            let Some(voice) = slot.as_mut() else {
                continue;
            };
            let VoiceKind::AppLoop { id, parked, .. } = &mut voice.kind else {
                continue;
            };
            if !shared.protocol.is_loop_live(*id) {
                let was_playing = !*parked && audible_before;
                let v = *voice;
                *slot = None;
                if was_playing && let Some(dst) = to_tail.get_mut(tail_count) {
                    *dst = Some(v);
                    tail_count += 1;
                }
            } else if !visible_now {
                *parked = true;
            }
        }

        for victim in to_tail.iter().take(tail_count).flatten() {
            self.start_fade_tail(shared, *victim, app_gain);
        }
    }

    fn has_live_or_pending_voice(&self, visible_now: bool) -> bool {
        if self.always_voice.is_some() || self.tails.iter().any(Option::is_some) {
            return true;
        }
        self.voices.iter().flatten().any(|v| match v.kind {
            VoiceKind::OneShot | VoiceKind::AlwaysLoop { .. } => true,
            VoiceKind::AppLoop { .. } => visible_now,
        })
    }

    fn count_live_or_pending_voices(&self, visible_now: bool) -> u32 {
        let mut count = u32::from(self.always_voice.is_some());
        for tail in &self.tails {
            if tail.is_some() {
                count += 1;
            }
        }
        for voice in self.voices.iter().flatten() {
            match voice.kind {
                VoiceKind::OneShot | VoiceKind::AlwaysLoop { .. } => count += 1,
                VoiceKind::AppLoop { .. } if visible_now => count += 1,
                VoiceKind::AppLoop { .. } => {}
            }
        }
        count
    }

    /// First callback after a start (MT-D5 §2.4, §5 test 4):
    /// alerts are placed first, and only the newest feel cue per sound is
    /// placed (older duplicates drop as `stale`).
    #[allow(clippy::too_many_arguments)]
    fn place_first_after_start(
        &mut self,
        shared: &Shared,
        io_table_ptr: *const BankTable,
        io_table_gen: u64,
        cmds: &[Command],
        entry_ns: u64,
        buf_hw_ns: u64,
        valid: bool,
        audible_ns: u64,
        frames: usize,
        visible_now: bool,
        feel_gain: f32,
        app_gain: f32,
    ) {
        // Pass 1: App commands (alerts, loops, warm) first so alerts are placed
        // ahead of feel cues accumulated while stopped.
        for &cmd in cmds {
            if cmd.kind() == CmdKind::Warm || cmd.source() == Source::App {
                self.place_command(
                    shared,
                    io_table_ptr,
                    io_table_gen,
                    cmd,
                    entry_ns,
                    buf_hw_ns,
                    valid,
                    audible_ns,
                    frames,
                    visible_now,
                    feel_gain,
                    app_gain,
                );
            }
        }
        // Pass 2: Feel commands — keep only the newest per `(bank_addr, slot)`.
        for (i, &cmd) in cmds.iter().enumerate() {
            if cmd.kind() != CmdKind::Play || cmd.source() != Source::Feel {
                continue;
            }
            let newer_exists = cmds.get(i + 1..).is_some_and(|rest| {
                rest.iter().any(|later| {
                    later.kind() == CmdKind::Play
                        && later.source() == Source::Feel
                        && later.bank_addr == cmd.bank_addr
                        && later.slot == cmd.slot
                })
            });
            if newer_exists {
                shared.protocol.stats.stale.fetch_add(1, Ordering::Relaxed);
            } else {
                self.place_command(
                    shared,
                    io_table_ptr,
                    io_table_gen,
                    cmd,
                    entry_ns,
                    buf_hw_ns,
                    valid,
                    audible_ns,
                    frames,
                    visible_now,
                    feel_gain,
                    app_gain,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_command(
        &mut self,
        shared: &Shared,
        io_table_ptr: *const BankTable,
        io_table_gen: u64,
        cmd: Command,
        entry_ns: u64,
        buf_hw_ns: u64,
        valid: bool,
        audible_ns: u64,
        frames: usize,
        visible_now: bool,
        feel_gain: f32,
        app_gain: f32,
    ) {
        match cmd.kind() {
            CmdKind::Warm | CmdKind::Stream => {}
            CmdKind::Loop => self.place_loop_command(
                shared,
                io_table_ptr,
                io_table_gen,
                cmd,
                entry_ns,
                buf_hw_ns,
                audible_ns,
                visible_now,
                app_gain,
            ),
            CmdKind::Play => self.place_play_command(
                shared,
                io_table_ptr,
                io_table_gen,
                cmd,
                entry_ns,
                buf_hw_ns,
                valid,
                audible_ns,
                frames,
                feel_gain,
                app_gain,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_loop_command(
        &mut self,
        shared: &Shared,
        io_table_ptr: *const BankTable,
        io_table_gen: u64,
        cmd: Command,
        entry_ns: u64,
        buf_hw_ns: u64,
        audible_ns: u64,
        visible_now: bool,
        app_gain: f32,
    ) {
        let stats = &shared.protocol.stats;
        let loop_id = LoopId::from_raw(cmd.loop_id);
        if !shared.protocol.is_loop_live(loop_id) {
            stats.stale.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some((pcm_bank, _clip)) =
            lookup_in_table(io_table_ptr, cmd.bank_index, cmd.bank_addr, cmd.slot)
        else {
            stats.unknown_at_io.fetch_add(1, Ordering::Relaxed);
            if loop_id.is_always() {
                shared.protocol.release_loop_slot(loop_id);
                stats.always_dropped.fetch_add(1, Ordering::Relaxed);
            }
            return;
        };
        let bank_ref = pcm_bank.bank;
        let birth = self.next_birth;
        self.next_birth = self.next_birth.wrapping_add(1);

        // An `Always` loop takes its reserved voice (a stop and a restart
        // drained in this callback fade the old one); an app loop takes one of
        // the shared voices under the app-loop cap.
        let (kind, dst) = if loop_id.is_always() {
            if let Some(prev) = self.always_voice.take() {
                self.start_fade_tail(shared, prev, app_gain);
            }
            (
                VoiceKind::AlwaysLoop { id: loop_id },
                &mut self.always_voice,
            )
        } else {
            let Some(dst) = self
                .alloc_loop_slot()
                .and_then(|slot_idx| self.voices.get_mut(slot_idx))
            else {
                stats.refused_voice.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let kind = VoiceKind::AppLoop {
                id: loop_id,
                origin_ns: audible_ns,
                parked: !visible_now,
            };
            (kind, dst)
        };
        *dst = Some(Voice {
            table_ptr: io_table_ptr,
            table_gen: io_table_gen,
            bank_addr: cmd.bank_addr,
            bank_index: cmd.bank_index,
            clip_slot: cmd.slot,
            source: Source::App,
            birth,
            kind,
            state: VoiceState::Playing {
                pos: 0,
                fade_in_rem: 0,
                start_offset: 0,
            },
        });
        shared.trace.record(
            bank_ref,
            cmd.slot,
            Source::App,
            false,
            0,
            entry_ns,
            audible_ns,
            buf_hw_ns,
            0,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn place_play_command(
        &mut self,
        shared: &Shared,
        io_table_ptr: *const BankTable,
        io_table_gen: u64,
        cmd: Command,
        entry_ns: u64,
        buf_hw_ns: u64,
        valid: bool,
        audible_ns: u64,
        frames: usize,
        feel_gain: f32,
        app_gain: f32,
    ) {
        let stats = &shared.protocol.stats;
        let Some((pcm_bank, _clip)) =
            lookup_in_table(io_table_ptr, cmd.bank_index, cmd.bank_addr, cmd.slot)
        else {
            stats.unknown_at_io.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let bank_ref = pcm_bank.bank;
        let source = cmd.source();
        let staged = cmd.staged();

        let (voice_state, late_ns) = if cmd.at_ns == 0 {
            (
                VoiceState::Playing {
                    pos: 0,
                    fade_in_rem: 0,
                    start_offset: 0,
                },
                0,
            )
        } else if !valid {
            stats.invalid_host_time.fetch_add(1, Ordering::Relaxed);
            (
                VoiceState::Playing {
                    pos: 0,
                    fade_in_rem: 0,
                    start_offset: 0,
                },
                0,
            )
        } else if cmd.at_ns > audible_ns.saturating_add(MAX_HORIZON_NS) {
            stats.too_far.fetch_add(1, Ordering::Relaxed);
            return;
        } else if cmd.at_ns < audible_ns {
            if source == Source::Feel && buf_hw_ns.saturating_sub(cmd.at_ns) > STALE_FEEL_NS {
                stats.stale.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let late = audible_ns - cmd.at_ns;
            if staged {
                stats.record_late_frame(source, late);
            } else {
                stats.record_late_at(late);
            }
            (
                VoiceState::Playing {
                    pos: 0,
                    fade_in_rem: 0,
                    start_offset: 0,
                },
                late,
            )
        } else {
            let offset = ns_to_frames_ceil(cmd.at_ns - audible_ns, self.sample_rate);
            if offset < frames {
                (
                    VoiceState::Playing {
                        pos: 0,
                        fade_in_rem: 0,
                        start_offset: offset,
                    },
                    0,
                )
            } else {
                (
                    VoiceState::Pending {
                        start_at_ns: cmd.at_ns,
                    },
                    0,
                )
            }
        };

        let Some(slot_idx) = self.alloc_oneshot_slot(shared, source, feel_gain, app_gain) else {
            stats.refused_voice.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let birth = self.next_birth;
        self.next_birth = self.next_birth.wrapping_add(1);
        if let Some(dst) = self.voices.get_mut(slot_idx) {
            *dst = Some(Voice {
                table_ptr: io_table_ptr,
                table_gen: io_table_gen,
                bank_addr: cmd.bank_addr,
                bank_index: cmd.bank_index,
                clip_slot: cmd.slot,
                source,
                birth,
                kind: VoiceKind::OneShot,
                state: voice_state,
            });
        }
        shared.trace.record(
            bank_ref, cmd.slot, source, staged, cmd.at_ns, entry_ns, audible_ns, buf_hw_ns, late_ns,
        );
    }

    fn alloc_loop_slot(&self) -> Option<usize> {
        let mut live_loops = 0usize;
        let mut free_slot = None;
        for (i, slot) in self.voices.iter().enumerate() {
            match slot {
                None if free_slot.is_none() => free_slot = Some(i),
                Some(v) if matches!(v.kind, VoiceKind::AppLoop { .. }) => live_loops += 1,
                _ => {}
            }
        }
        if live_loops >= MAX_APP_LOOP_VOICES {
            return None;
        }
        free_slot
    }

    fn alloc_oneshot_slot(
        &mut self,
        shared: &Shared,
        source: Source,
        feel_gain: f32,
        app_gain: f32,
    ) -> Option<usize> {
        let mut free_slot = None;
        let mut feel_count = 0usize;
        let mut oldest_feel: Option<(usize, u64)> = None;
        let mut oldest_alert: Option<(usize, u64)> = None;

        for (i, slot) in self.voices.iter().enumerate() {
            match slot {
                None => {
                    if free_slot.is_none() {
                        free_slot = Some(i);
                    }
                }
                Some(v) => match (v.kind, v.source) {
                    (VoiceKind::OneShot, Source::Feel) => {
                        feel_count += 1;
                        if oldest_feel.is_none_or(|(_, b)| v.birth < b) {
                            oldest_feel = Some((i, v.birth));
                        }
                    }
                    (VoiceKind::OneShot, Source::App) => {
                        if oldest_alert.is_none_or(|(_, b)| v.birth < b) {
                            oldest_alert = Some((i, v.birth));
                        }
                    }
                    (VoiceKind::AppLoop { .. } | VoiceKind::AlwaysLoop { .. }, _) => {}
                },
            }
        }

        match source {
            Source::Feel => {
                if feel_count >= MAX_FEEL_VOICES {
                    let (victim_idx, _) = oldest_feel?;
                    self.steal_voice(shared, victim_idx, feel_gain, app_gain);
                    Some(victim_idx)
                } else {
                    free_slot
                }
            }
            Source::App => {
                if let Some(idx) = free_slot {
                    Some(idx)
                } else if let Some((victim_idx, _)) = oldest_feel.or(oldest_alert) {
                    self.steal_voice(shared, victim_idx, feel_gain, app_gain);
                    Some(victim_idx)
                } else {
                    None
                }
            }
        }
    }

    fn steal_voice(&mut self, shared: &Shared, victim_idx: usize, feel_gain: f32, app_gain: f32) {
        shared.protocol.stats.stolen.fetch_add(1, Ordering::Relaxed);
        let Some(slot) = self.voices.get_mut(victim_idx) else {
            return;
        };
        let Some(victim) = slot.take() else {
            return;
        };
        let gain = match victim.source {
            Source::Feel => feel_gain,
            Source::App => app_gain,
        };
        self.start_fade_tail(shared, victim, gain);
    }

    fn start_fade_tail(&mut self, shared: &Shared, victim: Voice, gain: f32) {
        let VoiceState::Playing { pos, .. } = victim.state else {
            return;
        };
        let is_loop = matches!(
            victim.kind,
            VoiceKind::AppLoop { .. } | VoiceKind::AlwaysLoop { .. }
        );
        if let VoiceKind::AppLoop { parked: true, .. } = victim.kind {
            return;
        }
        for tail in &mut self.tails {
            if tail.is_none() {
                *tail = Some(FadeTail {
                    table_ptr: victim.table_ptr,
                    table_gen: victim.table_gen,
                    bank_addr: victim.bank_addr,
                    bank_index: victim.bank_index,
                    clip_slot: victim.clip_slot,
                    pos,
                    is_loop,
                    gain,
                    remaining: RAMP_SAMPLES as u16,
                });
                return;
            }
        }
        shared
            .protocol
            .stats
            .hard_cuts
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Recomputes pending voice offsets from this buffer's timestamp and
    /// unparks app loops in closed-form phase `(t - origin) mod len`.
    fn prepare_buffer_voices(
        &mut self,
        shared: &Shared,
        _buf_hw_ns: u64,
        valid: bool,
        audible_ns: u64,
        frames: usize,
        visible_now: bool,
    ) {
        let resume_at_ns = if visible_now {
            shared.protocol.resume_at_ns.load(Ordering::Acquire)
        } else {
            0
        };

        for voice in self.voices.iter_mut().flatten() {
            match &mut voice.kind {
                VoiceKind::OneShot => {
                    if let VoiceState::Pending { start_at_ns } = voice.state {
                        if !valid {
                            shared
                                .protocol
                                .stats
                                .invalid_host_time
                                .fetch_add(1, Ordering::Relaxed);
                            voice.state = VoiceState::Playing {
                                pos: 0,
                                fade_in_rem: 0,
                                start_offset: 0,
                            };
                        } else if start_at_ns <= audible_ns {
                            voice.state = VoiceState::Playing {
                                pos: 0,
                                fade_in_rem: 0,
                                start_offset: 0,
                            };
                        } else {
                            let offset =
                                ns_to_frames_ceil(start_at_ns - audible_ns, self.sample_rate);
                            if offset < frames {
                                voice.state = VoiceState::Playing {
                                    pos: 0,
                                    fade_in_rem: 0,
                                    start_offset: offset,
                                };
                            }
                        }
                    }
                }
                VoiceKind::AppLoop {
                    origin_ns, parked, ..
                } => {
                    if !visible_now {
                        *parked = true;
                    } else if *parked {
                        let offset = if !valid || resume_at_ns <= audible_ns {
                            0
                        } else {
                            ns_to_frames_ceil(resume_at_ns - audible_ns, self.sample_rate)
                        };
                        if offset < frames
                            && let Some((_, clip)) = lookup_in_table(
                                voice.table_ptr,
                                voice.bank_index,
                                voice.bank_addr,
                                voice.clip_slot,
                            )
                        {
                            let len = clip.len() as u64;
                            if len > 0 {
                                let elapsed = ns_to_frames_round(
                                    audible_ns.saturating_sub(*origin_ns),
                                    self.sample_rate,
                                );
                                let phase = (elapsed.saturating_add(offset as u64) % len) as usize;
                                *parked = false;
                                voice.state = VoiceState::Playing {
                                    pos: phase,
                                    fade_in_rem: RAMP_SAMPLES as u16,
                                    start_offset: offset,
                                };
                            }
                        }
                    }
                }
                VoiceKind::AlwaysLoop { .. } => {}
            }
        }
    }

    fn mix_all(
        &mut self,
        shared: &Shared,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        feel_gain: f32,
        app_gain: f32,
    ) -> bool {
        let mixed_voices = self.mix_voices(shared, out_l, out_r, frames, feel_gain, app_gain);
        let mixed_tails = self.mix_tails(out_l, out_r, frames);
        mixed_voices || mixed_tails
    }

    fn mix_voices(
        &mut self,
        shared: &Shared,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        feel_gain: f32,
        app_gain: f32,
    ) -> bool {
        let mut mixed_any = false;

        for slot in self
            .voices
            .iter_mut()
            .chain(core::iter::once(&mut self.always_voice))
        {
            let Some(voice) = slot.as_mut() else {
                continue;
            };
            if matches!(voice.kind, VoiceKind::AppLoop { parked: true, .. }) {
                continue;
            }
            let VoiceState::Playing {
                pos,
                fade_in_rem,
                start_offset,
            } = &mut voice.state
            else {
                continue;
            };
            let Some((_, clip)) = lookup_in_table(
                voice.table_ptr,
                voice.bank_index,
                voice.bank_addr,
                voice.clip_slot,
            ) else {
                drop_unreadable_voice(shared, slot);
                continue;
            };
            let (src_l, src_r) = clip.channels();
            let clip_len = src_l.len();
            if clip_len == 0 {
                drop_unreadable_voice(shared, slot);
                continue;
            }

            let gain = match voice.source {
                Source::Feel => feel_gain,
                Source::App => app_gain,
            };
            let is_loop = matches!(
                voice.kind,
                VoiceKind::AppLoop { .. } | VoiceKind::AlwaysLoop { .. }
            );
            let mut dst_pos = *start_offset;
            *start_offset = 0;

            while dst_pos < frames {
                if *pos >= clip_len {
                    if is_loop {
                        *pos = 0;
                    } else {
                        break;
                    }
                }
                let avail_dst = frames - dst_pos;
                let avail_src = clip_len - *pos;
                let chunk = if *fade_in_rem > 0 {
                    avail_dst.min(avail_src).min(usize::from(*fade_in_rem))
                } else {
                    avail_dst.min(avail_src)
                };
                if chunk == 0 {
                    break;
                }

                if gain != 0.0
                    && let (Some(dl), Some(dr), Some(sl), Some(sr)) = (
                        out_l.get_mut(dst_pos..dst_pos + chunk),
                        out_r.get_mut(dst_pos..dst_pos + chunk),
                        src_l.get(*pos..*pos + chunk),
                        src_r.get(*pos..*pos + chunk),
                    )
                {
                    if *fade_in_rem > 0 {
                        let done = RAMP_SAMPLES - usize::from(*fade_in_rem);
                        let step = gain / (RAMP_SAMPLES as f32);
                        let start = step * ((done + 1) as f32);
                        mix_add_ramp(dl, sl, start, step);
                        mix_add_ramp(dr, sr, start, step);
                    } else {
                        mix_add(dl, sl, gain);
                        mix_add(dr, sr, gain);
                    }
                    mixed_any = true;
                }

                if *fade_in_rem > 0 {
                    *fade_in_rem = fade_in_rem.saturating_sub(chunk as u16);
                }
                *pos += chunk;
                dst_pos += chunk;
                if is_loop && *pos >= clip_len {
                    *pos = 0;
                }
            }

            if !is_loop && *pos >= clip_len {
                *slot = None;
            }
        }

        mixed_any
    }

    fn mix_tails(&mut self, out_l: &mut [f32], out_r: &mut [f32], frames: usize) -> bool {
        let mut mixed_any = false;

        for slot in &mut self.tails {
            let Some(tail) = slot.as_mut() else {
                continue;
            };
            let Some((_, clip)) = lookup_in_table(
                tail.table_ptr,
                tail.bank_index,
                tail.bank_addr,
                tail.clip_slot,
            ) else {
                *slot = None;
                continue;
            };
            let (src_l, src_r) = clip.channels();
            let clip_len = src_l.len();
            if clip_len == 0 {
                *slot = None;
                continue;
            }

            let mut dst_pos = 0usize;
            while dst_pos < frames && tail.remaining > 0 {
                if tail.pos >= clip_len {
                    if tail.is_loop {
                        tail.pos = 0;
                    } else {
                        tail.remaining = 0;
                        break;
                    }
                }
                let avail_dst = frames - dst_pos;
                let avail_src = clip_len - tail.pos;
                let chunk = avail_dst.min(avail_src).min(usize::from(tail.remaining));
                if chunk == 0 {
                    break;
                }
                if tail.gain != 0.0
                    && let (Some(dl), Some(dr), Some(sl), Some(sr)) = (
                        out_l.get_mut(dst_pos..dst_pos + chunk),
                        out_r.get_mut(dst_pos..dst_pos + chunk),
                        src_l.get(tail.pos..tail.pos + chunk),
                        src_r.get(tail.pos..tail.pos + chunk),
                    )
                {
                    let step = -tail.gain / (RAMP_SAMPLES as f32);
                    let start = tail.gain * (f32::from(tail.remaining - 1) / (RAMP_SAMPLES as f32));
                    mix_add_ramp(dl, sl, start, step);
                    mix_add_ramp(dr, sr, start, step);
                    mixed_any = true;
                }
                tail.remaining = tail.remaining.saturating_sub(chunk as u16);
                tail.pos += chunk;
                dst_pos += chunk;
                if tail.is_loop && tail.pos >= clip_len {
                    tail.pos = 0;
                }
            }
            if tail.remaining == 0 {
                *slot = None;
            }
        }

        mixed_any
    }
}

#[inline]
fn effective_gain(proto: &crate::state::Protocol, source: Source) -> f32 {
    let idx = source as usize;
    let muted = proto
        .muted
        .get(idx)
        .is_some_and(|m| m.load(Ordering::Relaxed));
    if muted {
        return 0.0;
    }
    if source == Source::Feel && !proto.ui_sound_enabled.load(Ordering::Relaxed) {
        return 0.0;
    }
    proto
        .gain_bits
        .get(idx)
        .map_or(1.0, |g| f32::from_bits(g.load(Ordering::Relaxed)))
}

/// Drops a voice whose clip can no longer be read. The reserved voice's table
/// is pinned and empty clips are refused at load, so an `Always` loop never
/// reaches this today; if one ever does, its slot is freed and counted as at a
/// bank mismatch, so the output can still idle and a retry answers `Ok`
/// (MT-D5 §2.8).
#[inline]
fn drop_unreadable_voice(shared: &Shared, slot: &mut Option<Voice>) {
    if let Some(Voice {
        kind: VoiceKind::AlwaysLoop { id },
        ..
    }) = slot.take()
    {
        shared.protocol.release_loop_slot(id);
        shared
            .protocol
            .stats
            .always_dropped
            .fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
fn lookup_in_table<'a>(
    table_ptr: *const BankTable,
    bank_index: u8,
    bank_addr: u64,
    clip_slot: u16,
) -> Option<(&'a PcmBank, &'a PcmClip)> {
    if table_ptr.is_null() {
        return None;
    }
    // SAFETY: `table_ptr` was loaded from `BankStore::io_table`, which points
    // to an immutable `BankTable` kept alive by `Arc<Shared>` for the lifetime
    // of every IO consumer.
    #[allow(unsafe_code)]
    let table = unsafe { &*table_ptr };
    table.lookup(bank_index, bank_addr, clip_slot)
}

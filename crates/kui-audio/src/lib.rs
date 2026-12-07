//! Platform-free audio cue core, lock-free command ring, seven-value run-state
//! machine, app-scoped loops and 32-voice scalar + NEON mixer (MT-D5 / ADR-059).
//!
//! - [`Audio`] owns the shared state and the parked control thread.
//! - [`SoundTx`] is a cheap `Send + Sync + Clone` non-blocking handle for alerts
//!   and frame-staged cues from any thread.
//! - [`WindowSlot`] tracks a window's visibility bit without pushing onto the
//!   command ring.
//! - Platform backends (`platform::macos` AUHAL and `platform::stub`) land in
//!   AU-1c; WAV decoding and offline resampling land in AU-1b; `Scope::Always`
//!   lands in AU-3.

#![deny(unsafe_code)]

mod bank;
mod core;
mod mixer;
mod ring;
mod state;
mod sync;
pub mod testing;
mod trace;

use std::fmt;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kui_frame::qos::set_current_thread_user_interactive;
use kui_frame::timings::{stamp_ns, timing_epoch};
pub use kui_types::sound::{Clip, Sound, SoundBank, Source};

use crate::bank::BankStore;
use crate::ring::Command;
use crate::state::{ControlStep, DeviceReturnOutcome, Protocol, StopOutcome};
use crate::sync::{Ordering, fence};
use crate::trace::TraceRing;

pub use crate::bank::{LoadError, PcmClip};
pub use crate::core::{
    MAX_APP_LOOP_VOICES, MAX_FEEL_VOICES, MAX_HORIZON_NS, MAX_TAILS, MAX_VOICES, RAMP_SAMPLES,
    RenderResult, STALE_FEEL_NS,
};
pub use crate::state::{AudioStats, LoopId, RunState, Scope, Sent};
pub use crate::trace::{TRACE_CAPACITY, VoiceTrace};

/// Configuration for [`Audio::open`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    /// Command ring capacity (power of two, >= 2). Default: 256.
    pub ring: u32,
    /// Requested IO buffer size in frames. Default: 128.
    pub frames: u32,
    /// Idle duration before stopping the output unit. Default: 2 s.
    pub idle_tail: Duration,
    /// Output device selection. Default: [`Output::Default`].
    pub output: Output,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            ring: 256,
            frames: 128,
            idle_tail: Duration::from_secs(2),
            output: Output::Default,
        }
    }
}

/// Output device target (MT-D5 §2.3, Q2).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Output {
    /// System default output device.
    #[default]
    Default,
}

/// Error returned by [`Audio::open`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioError {
    /// `AudioConfig::ring` must be a power of two and at least 2.
    InvalidRingCapacity(u32),
    /// `AudioConfig::frames` must be at least 1.
    InvalidFrameCount(u32),
    /// Failed to spawn the audio control thread.
    ControlThreadSpawn(String),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRingCapacity(n) => {
                write!(
                    f,
                    "audio ring capacity must be a power of two >= 2, got {n}"
                )
            }
            Self::InvalidFrameCount(n) => {
                write!(f, "audio buffer frames must be >= 1, got {n}")
            }
            Self::ControlThreadSpawn(msg) => {
                write!(f, "failed to spawn audio control thread: {msg}")
            }
        }
    }
}

impl std::error::Error for AudioError {}

pub(crate) enum DeviceEvent {
    Lost,
    Returned,
}

pub(crate) trait AudioBackend: Send {
    fn start(&mut self) -> Result<(), ()>;
    fn stop(&mut self);
    fn dispose(&mut self);
    fn buffer_period(&self) -> Duration;
    fn take_device_event(&mut self) -> Option<DeviceEvent>;
}

/// Stub no-output backend used by `Audio::open` until AU-1c wires macOS AUHAL.
struct StubBackend;

impl AudioBackend for StubBackend {
    fn start(&mut self) -> Result<(), ()> {
        Err(())
    }

    fn stop(&mut self) {}

    fn dispose(&mut self) {}

    fn buffer_period(&self) -> Duration {
        Duration::from_millis(3)
    }

    fn take_device_event(&mut self) -> Option<DeviceEvent> {
        None
    }
}

/// State shared across `Audio`, every `SoundTx`, every `WindowSlot` and the IO
/// callback.
pub(crate) struct Shared {
    pub(crate) protocol: Protocol,
    pub(crate) banks: BankStore,
    pub(crate) trace: TraceRing,
}

impl Shared {
    fn new(ring_capacity: u32, initial_state: RunState) -> Self {
        Self {
            protocol: Protocol::new(ring_capacity, initial_state),
            banks: BankStore::new(),
            trace: TraceRing::new(),
        }
    }
}

/// Owner of the audio subsystem and its control thread (MT-D5 §2.3).
///
/// Dropping `Audio` stores [`RunState::Closed`], unparks the control thread,
/// stops and disposes of the output unit, counts any commands left in the ring
/// as `no_output`, and joins the control thread.
pub struct Audio {
    pub(crate) shared: Arc<Shared>,
    control: Option<JoinHandle<()>>,
    manual_dispose: Option<Box<dyn FnOnce() + Send>>,
}

impl fmt::Debug for Audio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Audio")
            .field("state", &self.shared.protocol.load_state())
            .finish()
    }
}

impl Audio {
    /// Allocates the ring, tables and trace buffer, initializes the process
    /// timing epoch, and spawns the parked control thread. Starts no output.
    ///
    /// In AU-1a (before AU-1c adds the macOS AUHAL backend), `Audio::open` uses
    /// the platform-free stub backend (`NoOutput`). Use `testing::FakeOutput`
    /// for deterministic headless playback.
    pub fn open(config: AudioConfig) -> Result<Self, AudioError> {
        Self::open_with_backend(config, RunState::NoOutput, Box::new(StubBackend))
    }

    pub(crate) fn open_with_backend(
        config: AudioConfig,
        initial_state: RunState,
        backend: Box<dyn AudioBackend>,
    ) -> Result<Self, AudioError> {
        validate_config(config)?;
        // Ensure the process-wide timing epoch exists before the first output
        // start or `play_at` call (MT-D5 §4).
        let _ = timing_epoch();

        let shared = Arc::new(Shared::new(config.ring, initial_state));
        let ctrl_shared = Arc::clone(&shared);
        let idle_tail = config.idle_tail;
        let handle = thread::Builder::new()
            .name("kui-audio-ctrl".to_owned())
            .spawn(move || run_control_thread(ctrl_shared, backend, idle_tail))
            .map_err(|e| AudioError::ControlThreadSpawn(e.to_string()))?;

        shared
            .protocol
            .register_control_thread(handle.thread().clone());
        // Wake once in case anything checked before registration completed.
        handle.thread().unpark();

        Ok(Self {
            shared,
            control: Some(handle),
            manual_dispose: None,
        })
    }

    pub(crate) fn open_manual(
        config: AudioConfig,
        initial_state: RunState,
        on_drop: Box<dyn FnOnce() + Send>,
    ) -> Result<Self, AudioError> {
        validate_config(config)?;
        let _ = timing_epoch();
        let shared = Arc::new(Shared::new(config.ring, initial_state));
        Ok(Self {
            shared,
            control: None,
            manual_dispose: Some(on_drop),
        })
    }

    /// Loads pre-decoded PCM clips for `bank` (AU-1a seam; AU-1b adds WAV
    /// decoding and resampling in `Audio::load`).
    pub fn load_pcm(&self, bank: &'static SoundBank, clips: Vec<PcmClip>) -> Result<(), LoadError> {
        self.shared
            .banks
            .load_pcm(&self.shared.protocol, bank, clips)
    }

    /// Unloads `bank`. Voices already playing finish from the retired table;
    /// queued commands not yet drained drop at IO with `unknown_at_io`.
    pub fn unload(&self, bank: &'static SoundBank) {
        self.shared.banks.unload(&self.shared.protocol, bank);
    }

    /// Returns a `Send + Sync + Clone` non-blocking handle to this audio core.
    pub fn tx(&self) -> SoundTx {
        SoundTx {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Sets per-source linear gain (non-finite or negative values clamp to 0).
    pub fn set_gain(&self, source: Source, gain: f32) {
        let clamped = if gain.is_finite() && gain > 0.0 {
            gain
        } else {
            0.0
        };
        self.shared.protocol.gain_bits[source as usize].store(clamped.to_bits(), Ordering::Relaxed);
    }

    /// Sets per-source mute flag.
    pub fn set_muted(&self, source: Source, muted: bool) {
        self.shared.protocol.muted[source as usize].store(muted, Ordering::Relaxed);
    }

    /// Keeps the output running while idle; `true` on a stopped output starts
    /// it. Process-wide; newest write wins.
    pub fn hold_warm(&self, warm: bool) {
        self.shared.protocol.set_hold_warm(warm);
    }

    /// Reads a snapshot of the relaxed diagnostic counters.
    pub fn stats(&self) -> AudioStats {
        self.shared.protocol.stats.snapshot()
    }

    /// Copies up to 64 recently placed voice traces into `out`, sorted by
    /// ascending `seq`, returning the count written.
    pub fn trace(&self, out: &mut [VoiceTrace; TRACE_CAPACITY]) -> usize {
        self.shared.trace.snapshot(out)
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.shared.protocol.drop_close();
        if let Some(handle) = self.control.take() {
            let _ = handle.join();
        } else {
            // Manual test mode has no control thread: wait on the callback
            // barrier before draining leftover ring items.
            let mut started = false;
            let dispose = self.manual_dispose.take();
            self.shared.protocol.control_drop_path(&mut started, |_| {
                if let Some(dispose) = dispose {
                    dispose();
                }
            });
        }
    }
}

/// Non-blocking `Send + Sync + Clone` handle to [`Audio`] (MT-D5 §2.3).
///
/// Cloning is one `Arc` increment. Sending never locks, never allocates and
/// never reads a clock.
#[derive(Clone)]
pub struct SoundTx {
    shared: Arc<Shared>,
}

impl fmt::Debug for SoundTx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SoundTx { .. }")
    }
}

impl SoundTx {
    /// Plays an app alert as soon as the output can place it. Never counts late.
    #[inline]
    pub fn play(&self, sound: Sound) -> Sent {
        self.send_play(sound, 0, false, Source::App)
    }

    /// Schedules an app alert at `at` (converted into stamp-domain ns). Starts
    /// more than 1 s ahead are dropped (`too_far`); past starts play at once
    /// and count `late_at`.
    #[inline]
    pub fn play_at(&self, sound: Sound, at: Instant) -> Sent {
        self.send_play(sound, stamp_ns(at), false, Source::App)
    }

    /// Schedules a staged cue at `at_ns` in `stamp_ns`'s domain (0 = now).
    /// Past starts count `late_frame[source]` (never `late_at`).
    #[inline]
    pub fn cue_at_ns(&self, sound: Sound, at_ns: u64, source: Source) -> Sent {
        self.send_play(sound, at_ns, true, source)
    }

    /// Starts a looping sound under `scope`.
    ///
    /// Returns `Err(Sent::Busy)` when four app loops are live, `Err(Sent::Full)`
    /// when the ring is full (nothing is claimed), `Err(Sent::Unknown)` for an
    /// unloaded bank, or `Err(Sent::NoOutput)` when closed / without output.
    pub fn start_loop(&self, sound: Sound, scope: Scope) -> Result<LoopId, Sent> {
        let proto = &self.shared.protocol;
        let st = proto.load_state();
        if matches!(st, RunState::NoOutput | RunState::Closed) {
            proto.stats.no_output.fetch_add(1, Ordering::Relaxed);
            return Err(Sent::NoOutput);
        }
        let Some(bank_index) = proto.find_bank_index(sound.bank()) else {
            proto.stats.unknown.fetch_add(1, Ordering::Relaxed);
            return Err(Sent::Unknown);
        };
        let bank_addr = ::core::ptr::from_ref(sound.bank()) as usize as u64;
        match scope {
            Scope::App => proto.start_app_loop_with_state(st, bank_addr, sound.slot(), bank_index),
        }
    }

    /// Stops the loop identified by `id`. Infallible; a stale id stops nothing.
    #[inline]
    pub fn stop_loop(&self, id: LoopId) {
        self.shared.protocol.release_app_loop_slot(id);
    }

    /// Stops every live loop of `scope`. Infallible.
    #[inline]
    pub fn stop_loops(&self, scope: Scope) {
        match scope {
            Scope::App => self.shared.protocol.stop_all_app_loops(),
        }
    }

    /// Pre-arms the output ahead of a likely sound.
    #[inline]
    pub fn warm(&self) -> Sent {
        self.shared.protocol.push_command(Command::warm())
    }

    /// Allocates one of 64 window visibility bits for `kui-app`'s windows.
    pub fn window_slot(&self) -> Option<WindowSlot> {
        let bit = self.shared.protocol.alloc_window_bit()?;
        Some(WindowSlot {
            shared: Arc::clone(&self.shared),
            bit,
        })
    }

    #[inline]
    fn send_play(&self, sound: Sound, at_ns: u64, staged: bool, source: Source) -> Sent {
        let proto = &self.shared.protocol;
        let st = proto.load_state();
        if matches!(st, RunState::NoOutput | RunState::Closed) {
            proto.stats.no_output.fetch_add(1, Ordering::Relaxed);
            return Sent::NoOutput;
        }
        let Some(bank_index) = proto.find_bank_index(sound.bank()) else {
            proto.stats.unknown.fetch_add(1, Ordering::Relaxed);
            return Sent::Unknown;
        };
        let bank_addr = ::core::ptr::from_ref(sound.bank()) as usize as u64;
        let cmd = Command::play(at_ns, bank_addr, sound.slot(), bank_index, staged, source);
        proto.push_command_with_state(st, cmd)
    }
}

/// Exclusive ownership of one window visibility bit (MT-D5 §2.3, §2.8).
///
/// Intentionally neither `Copy` nor `Clone`; dropping it clears its visibility
/// bit and frees the slot.
pub struct WindowSlot {
    shared: Arc<Shared>,
    bit: u8,
}

impl fmt::Debug for WindowSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowSlot")
            .field("bit", &self.bit)
            .finish()
    }
}

impl WindowSlot {
    /// Marks this window visible at `at_ns`. Wakes a stopped output only when
    /// the process visibility mask goes from empty to non-empty with a live
    /// app loop.
    #[inline]
    pub fn visible(&self, at_ns: u64) {
        self.shared.protocol.set_window_visible(self.bit, at_ns);
    }

    /// Marks this window hidden. Infallible and never wakes the output.
    #[inline]
    pub fn hidden(&self) {
        self.shared.protocol.set_window_hidden(self.bit);
    }
}

impl Drop for WindowSlot {
    fn drop(&mut self) {
        self.shared.protocol.free_window_bit(self.bit);
    }
}

fn validate_config(config: AudioConfig) -> Result<(), AudioError> {
    if config.ring < 2 || !config.ring.is_power_of_two() {
        return Err(AudioError::InvalidRingCapacity(config.ring));
    }
    if config.frames == 0 {
        return Err(AudioError::InvalidFrameCount(config.frames));
    }
    Ok(())
}

struct IdleTracker {
    started_at_ns: u64,
    min_idle_start_ns: u64,
    idle_since: Option<Instant>,
    last_activity_seq: u64,
}

impl IdleTracker {
    fn new(initial_seq: u64) -> Self {
        Self {
            started_at_ns: 0,
            min_idle_start_ns: 0,
            idle_since: None,
            last_activity_seq: initial_seq,
        }
    }

    fn on_started(&mut self, proto: &Protocol) {
        let now = Instant::now();
        let now_ns = stamp_ns(now);
        self.started_at_ns = now_ns;
        self.min_idle_start_ns = now_ns;
        self.idle_since = Some(now);
        self.last_activity_seq = proto.io_activity_seq.load(Ordering::Relaxed);
    }

    fn on_stop_aborted(&mut self, proto: &Protocol) {
        let now = Instant::now();
        self.min_idle_start_ns = stamp_ns(now);
        self.idle_since = Some(now);
        self.last_activity_seq = proto.io_activity_seq.load(Ordering::Relaxed);
    }

    fn on_stopped(&mut self) {
        self.idle_since = None;
    }
}

fn try_start_unit(
    proto: &Protocol,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
) -> ControlStep {
    let t0 = Instant::now();
    let step = proto.control_start(started, || backend.start());
    if step == ControlStep::Ok {
        proto.stats.record_start_ns(t0.elapsed().as_nanos() as u64);
        idle.on_started(proto);
    }
    step
}

fn run_stop_handshake(
    proto: &Protocol,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
) -> bool {
    let stop_timeout = backend
        .buffer_period()
        .saturating_mul(2)
        .saturating_add(Duration::from_millis(1));
    let deadline = Instant::now() + stop_timeout;
    let poll_slice = backend
        .buffer_period()
        .min(Duration::from_millis(1))
        .max(Duration::from_micros(250));
    loop {
        let at_deadline = Instant::now() >= deadline;
        match proto.control_poll_stopping(at_deadline, started, || backend.stop()) {
            StopOutcome::WaitMore => {
                let rem = deadline.saturating_duration_since(Instant::now());
                thread::park_timeout(rem.min(poll_slice));
            }
            StopOutcome::Aborted => {
                idle.on_stop_aborted(proto);
                return false;
            }
            StopOutcome::Stopped => {
                idle.on_stopped();
                return false;
            }
            StopOutcome::RestartWanted => {
                idle.on_stopped();
                return try_start_unit(proto, backend, started, idle) == ControlStep::Drop;
            }
            StopOutcome::Drop => return true,
        }
    }
}

fn run_control_thread(
    shared: Arc<Shared>,
    mut backend: Box<dyn AudioBackend>,
    idle_tail: Duration,
) {
    let _ = set_current_thread_user_interactive();
    let proto = &shared.protocol;
    let mut started = false;
    let mut idle = IdleTracker::new(proto.io_activity_seq.load(Ordering::Relaxed));

    loop {
        if let Some(event) = backend.take_device_event() {
            match event {
                DeviceEvent::Lost => {
                    if proto.control_device_lost(&mut started, || backend.stop())
                        == ControlStep::Drop
                    {
                        break;
                    }
                    idle.on_stopped();
                }
                DeviceEvent::Returned => match proto.control_device_returned() {
                    DeviceReturnOutcome::Drop => break,
                    DeviceReturnOutcome::StartWanted => {
                        if try_start_unit(proto, &mut *backend, &mut started, &mut idle)
                            == ControlStep::Drop
                        {
                            break;
                        }
                    }
                    DeviceReturnOutcome::Stopped | DeviceReturnOutcome::Unchanged => {}
                },
            }
        }

        match proto.load_state() {
            RunState::Closed => break,
            RunState::NoOutput => thread::park(),
            RunState::Stopped => {
                if proto.wanted() {
                    if try_start_unit(proto, &mut *backend, &mut started, &mut idle)
                        == ControlStep::Drop
                    {
                        break;
                    }
                } else {
                    thread::park();
                    fence(Ordering::SeqCst);
                }
            }
            RunState::Starting => thread::yield_now(),
            RunState::Running => {
                let now = Instant::now();
                let now_ns = stamp_ns(now);
                let seq = proto.io_activity_seq.load(Ordering::Relaxed);
                if seq != idle.last_activity_seq {
                    idle.last_activity_seq = seq;
                    idle.idle_since = None;
                }
                if proto.is_idle_for_stop() {
                    let last_io = proto.last_active_ns.load(Ordering::Relaxed);
                    let elapsed = if last_io >= idle.started_at_ns && last_io <= now_ns {
                        let anchor = last_io.max(idle.min_idle_start_ns);
                        Duration::from_nanos(now_ns.saturating_sub(anchor))
                    } else {
                        let since = *idle.idle_since.get_or_insert(now);
                        now.saturating_duration_since(since)
                    };
                    if elapsed >= idle_tail {
                        match proto.control_begin_stop() {
                            ControlStep::Drop => break,
                            ControlStep::Retry => continue,
                            ControlStep::Ok => {}
                        }
                        if run_stop_handshake(proto, &mut *backend, &mut started, &mut idle) {
                            break;
                        }
                    } else {
                        thread::park_timeout(idle_tail.saturating_sub(elapsed));
                    }
                } else {
                    idle.idle_since = None;
                    if proto.hold_warm.0.load(Ordering::Acquire) || proto.loops_wanted() {
                        idle.min_idle_start_ns = now_ns;
                    }
                    thread::park_timeout(idle_tail.max(Duration::from_millis(1)));
                }
            }
            RunState::Stopping | RunState::Quiesced => {
                match proto.control_poll_stopping(true, &mut started, || backend.stop()) {
                    StopOutcome::Drop => break,
                    StopOutcome::Aborted => idle.on_stop_aborted(proto),
                    StopOutcome::Stopped | StopOutcome::RestartWanted | StopOutcome::WaitMore => {
                        idle.on_stopped();
                    }
                }
            }
        }
    }

    proto.control_drop_path(&mut started, |was_started| {
        if was_started {
            backend.stop();
        }
        backend.dispose();
    });
}

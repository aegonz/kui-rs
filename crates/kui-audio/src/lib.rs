//! Platform-free audio cue core, lock-free command ring, seven-value run-state
//! machine, app-scoped loops, 32-voice scalar + NEON mixer, offline WAV/sinc
//! banks and macOS CoreAudio AUHAL output (MT-D5 / ADR-059).
//!
//! - [`Audio`] owns the shared state and the parked control thread.
//! - [`SoundTx`] is a cheap `Send + Sync + Clone` non-blocking handle for alerts
//!   and frame-staged cues from any thread.
//! - [`WindowSlot`] tracks a window's visibility bit without pushing onto the
//!   command ring.
//! - `Audio::open` selects macOS AUHAL (`DefaultOutput`) on macOS and the
//!   `NoOutput` stub elsewhere (or under `--features force-stub`).
//! - `Scope::Always` keeps one loop playing while every window is hidden, in a
//!   fifth loop slot with a voice of its own, until the app stops it.

#![deny(unsafe_code)]
// With the stub backend (every target but macOS, or macOS under the
// `force-stub` test switch) and without the fakes, nothing drives the
// device paths, so most of the crate is unused there. No macOS build that
// ships is in this set: it keeps every warning. When another target gets a
// real backend, narrow this with `platform::open_default_backend`'s cfg.
#![cfg_attr(
    all(
        not(test),
        not(feature = "testing"),
        any(not(target_os = "macos"), feature = "force-stub")
    ),
    allow(dead_code, unused_imports)
)]

mod bank;
mod core;
mod mixer;
mod platform;
mod resample;
mod ring;
mod state;
mod sync;
// The fakes, for this crate's tests and benches and what asks for its
// `testing` feature. Not API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing;
mod trace;
mod wav;

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kui_frame::qos::{set_current_thread_user_initiated, set_current_thread_user_interactive};
use kui_frame::timings::{stamp_ns, timing_epoch};
pub use kui_types::sound::{Clip, Sound, SoundBank, Source};

use crate::bank::{BankStore, PcmBank, resample_snapshot};
use crate::ring::Command;
use crate::state::{ControlStep, DeviceReturnOutcome, MAX_BANKS, Protocol, StopOutcome};
use crate::sync::{Ordering, fence};
use crate::trace::TraceRing;

pub use crate::bank::{LoadError, MAX_BANK_BYTES, MAX_CLIP_DURATION_SECS, PcmClip};
pub use crate::core::{
    MAX_APP_LOOP_VOICES, MAX_FEEL_VOICES, MAX_HORIZON_NS, MAX_TAILS, MAX_VOICES, RAMP_SAMPLES,
    RenderResult, STALE_FEEL_NS,
};
pub use crate::resample::{resample_channel, resample_clip};
pub use crate::state::{AudioStats, LoopId, OutputLatency, RunState, Scope, Sent};
pub use crate::trace::{TRACE_CAPACITY, VoiceTrace};
pub use crate::wav::{DecodedWav, MAX_SAMPLE_RATE, decode_wav};

/// Gap without an IO callback (or device/rate/alive event) while `Running`
/// after which the control thread forces a stall restart (500 ms, MT-D5 §2.4).
pub const STALL_THRESHOLD_NS: u64 = 500_000_000;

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
    RateChanged(u32),
    DeviceActivity,
    ServiceRestarted,
}

pub(crate) trait AudioBackend: Send {
    fn initial_sample_rate(&self) -> u32 {
        48_000
    }
    fn start(&mut self) -> Result<(), ()>;
    fn stop(&mut self);
    fn dispose(&mut self);
    fn set_format_rate(&mut self, _sample_rate: u32) {}
    fn on_control_thread_start(&mut self, _thread: thread::Thread) {}
    fn on_running_wake(&mut self, _proto: &Protocol) {}
    fn now_ns(&self) -> u64 {
        stamp_ns(Instant::now())
    }
    fn on_resample_hook(&self) -> Option<Arc<dyn Fn(u32) + Send + Sync>> {
        None
    }
    fn buffer_period(&self) -> Duration;
    fn take_device_event(&mut self) -> Option<DeviceEvent>;
    /// Whether this backend can never output: no device will ever drain
    /// the ring (the stub).
    fn never_outputs(&self) -> bool {
        false
    }
    /// Whether a start that failed can be retried (F-768): the output device
    /// is still present and alive. `false` (the default, and when no device
    /// exists) leaves `NoOutput` parked until a device notification.
    fn start_retry_ready(&mut self) -> bool {
        false
    }
    /// Retries a failed start's device: binds the default output again,
    /// which queues [`DeviceEvent::Returned`] once it takes the format.
    fn retry_start(&mut self) {}
}

/// State shared across `Audio`, every `SoundTx`, every `WindowSlot` and the IO
/// callback.
pub(crate) struct Shared {
    pub(crate) protocol: Protocol,
    pub(crate) banks: BankStore,
    pub(crate) trace: TraceRing,
    pub(crate) output_latency: Mutex<OutputLatency>,
    /// The backend can never output ([`AudioBackend::never_outputs`]): set
    /// once at open, before any sender exists.
    pub(crate) never_outputs: AtomicBool,
    #[cfg(target_os = "macos")]
    pub(crate) macos_diag: Arc<platform::macos::MacosDiag>,
}

impl Shared {
    pub(crate) fn new(ring_capacity: u32, initial_state: RunState, sample_rate: u32) -> Self {
        Self {
            protocol: Protocol::new(ring_capacity, initial_state),
            banks: BankStore::new(sample_rate),
            trace: TraceRing::new(),
            output_latency: Mutex::new(OutputLatency {
                sample_rate: sample_rate.max(1),
                ..OutputLatency::default()
            }),
            never_outputs: AtomicBool::new(false),
            #[cfg(target_os = "macos")]
            macos_diag: Arc::new(platform::macos::MacosDiag::new()),
        }
    }

    pub(crate) fn set_output_latency(&self, latency: OutputLatency) {
        *self
            .output_latency
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = latency;
    }

    pub(crate) fn output_latency(&self) -> OutputLatency {
        *self
            .output_latency
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Owner of the audio subsystem and its control thread (MT-D5 §2.3).
///
/// Open one per process. `kAudioHardwarePropertySleepingIsAllowed` is
/// process-wide and each `Audio` writes its own value (0 while its
/// [`Scope::Always`] loop is live, 1 otherwise) at a start, at a stop, and
/// at a running wake that wants a value other than its last write: a second
/// `Audio`'s start or stop writes 1 over a live alarm's 0, and the 1 stays
/// until the first one's output stops or restarts (F-765). A write refused
/// at a running wake is tried again at the next one; a write refused at a
/// stop or at the drop stays until the next start.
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
    /// timing epoch, opens the platform output backend (macOS AUHAL
    /// `DefaultOutput` on macOS, or the `NoOutput` stub elsewhere / under
    /// `force-stub`), and spawns the parked control thread. Starts no output.
    pub fn open(config: AudioConfig) -> Result<Self, AudioError> {
        Self::open_with_factory(config, |shared| {
            platform::open_default_backend(shared, config)
        })
    }

    /// Opens an [`Audio`] instance backed by the platform-free `NoOutput` stub
    /// regardless of host OS (MT-D5 §2.15, §5 AU-1c test 8).
    pub fn open_stub(config: AudioConfig) -> Result<Self, AudioError> {
        Self::open_with_factory(config, |_| {
            (RunState::NoOutput, Box::new(platform::stub::StubBackend))
        })
    }

    pub(crate) fn open_with_factory<F>(
        config: AudioConfig,
        make_backend: F,
    ) -> Result<Self, AudioError>
    where
        F: FnOnce(Arc<Shared>) -> (RunState, Box<dyn AudioBackend>),
    {
        validate_config(config)?;
        // Ensure the process-wide timing epoch exists before the first output
        // start or `play_at` call (MT-D5 §4).
        let _ = timing_epoch();

        let shared = Arc::new(Shared::new(config.ring, RunState::NoOutput, 48_000));
        let (initial_state, backend) = make_backend(Arc::clone(&shared));
        shared
            .never_outputs
            .store(backend.never_outputs(), Ordering::Relaxed);
        shared
            .protocol
            .run_state
            .0
            .store(initial_state as u8, Ordering::Release);
        shared
            .banks
            .active_sample_rate
            .store(backend.initial_sample_rate().max(1), Ordering::Release);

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

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn open_with_backend(
        config: AudioConfig,
        initial_state: RunState,
        backend: Box<dyn AudioBackend>,
    ) -> Result<Self, AudioError> {
        Self::open_with_factory(config, move |_| (initial_state, backend))
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn open_manual(
        config: AudioConfig,
        initial_state: RunState,
        sample_rate: u32,
        on_drop: Box<dyn FnOnce() + Send>,
    ) -> Result<Self, AudioError> {
        validate_config(config)?;
        let _ = timing_epoch();
        let shared = Arc::new(Shared::new(config.ring, initial_state, sample_rate.max(1)));
        Ok(Self {
            shared,
            control: None,
            manual_dispose: Some(on_drop),
        })
    }

    /// Decodes WAV clips in `bank` (PCM16, PCM24 or IEEE-754 f32, mono or
    /// stereo), resamples them to the active output sample rate on the
    /// caller's thread, and publishes them to the IO thread (MT-D5 §2.3, §2.9).
    ///
    /// At most 16 banks may be loaded simultaneously. Enforces the 10 s per-clip
    /// and 16 MiB per-bank caps.
    pub fn load(&self, bank: &'static SoundBank) -> Result<(), LoadError> {
        let res = self.shared.banks.load_wav(&self.shared.protocol, bank);
        if res.is_ok() {
            self.shared.protocol.unpark_control();
        }
        res
    }

    /// Loads pre-decoded PCM clips for `bank` at the active output sample rate.
    pub fn load_pcm(&self, bank: &'static SoundBank, clips: Vec<PcmClip>) -> Result<(), LoadError> {
        let res = self
            .shared
            .banks
            .load_pcm(&self.shared.protocol, bank, clips);
        if res.is_ok() {
            self.shared.protocol.unpark_control();
        }
        res
    }

    /// Unloads `bank`. Voices already playing finish from the retired table;
    /// queued commands not yet drained drop at IO with `unknown_at_io`.
    /// When the output is stopped and no kept voice references the old table,
    /// its memory is freed immediately.
    pub fn unload(&self, bank: &'static SoundBank) {
        self.shared.banks.unload(&self.shared.protocol, bank);
        self.shared.protocol.unpark_control();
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

    /// Sets whether OS UI-sound effects (`Source::Feel`) are enabled.
    ///
    /// Never silences [`Source::App`] alerts (MT-D5 §2.9, §5 AU-1c test 6).
    /// On macOS, the control thread also refreshes this from
    /// `com.apple.sound.uiaudio.enabled` at each start and, while running,
    /// at most every 2 s.
    pub fn set_ui_sounds(&self, enabled: bool) {
        self.shared
            .protocol
            .ui_sound_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Returns whether OS UI-sound effects (`Source::Feel`) are currently enabled.
    pub fn ui_sounds_enabled(&self) -> bool {
        self.shared
            .protocol
            .ui_sound_enabled
            .load(Ordering::Relaxed)
    }

    /// Returns the cached output latency breakdown in nanoseconds (MT-D5 §2.5).
    pub fn output_latency(&self) -> OutputLatency {
        self.shared.output_latency()
    }

    /// Returns the current seven-value output [`RunState`].
    pub fn run_state(&self) -> RunState {
        self.shared.protocol.load_state()
    }

    /// Returns the relaxed count of control-thread wakes from park (for idle
    /// and overload diagnostics, MT-D5 §5 AU-1c tests 4 and 5).
    pub fn control_wakes(&self) -> u64 {
        self.shared.protocol.control_wakes.load(Ordering::Relaxed)
    }

    /// Keeps the output running while idle; `true` on a stopped output starts
    /// it, and on a `NoOutput` one whose start failed on a device still
    /// present retries the start (F-768). Process-wide; newest write wins.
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
            let banks = &self.shared.banks;
            self.shared.protocol.control_drop_path(&mut started, |_| {
                if let Some(dispose) = dispose {
                    dispose();
                }
                banks.mark_unit_stopped();
            });
            self.shared.banks.reclaim_retired(&self.shared.protocol);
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
    /// - `Scope::App`: fails with `Err(Sent::Busy)` when four app loops are
    ///   live, or `Err(Sent::NoOutput)` in `NoOutput`/`Closed`.
    /// - `Scope::Always`: fails with `Err(Sent::Busy)` (counted
    ///   `always_refused`) while one is live, before the bank is looked up;
    ///   allowed during `NoOutput` (it claims, pushes and wakes the control
    ///   thread: a start that failed on a device still present is retried at
    ///   once when nothing live was already wanted, else at the next due try,
    ///   then with a backoff of 100 ms doubling to 1 s; with no device it
    ///   sounds once one returns) and refused with `Err(Sent::NoOutput)`
    ///   when `Closed` or on the no-output stub ([`Audio::open_stub`], and
    ///   [`Audio::open`] where no output unit exists), which has no device to
    ///   return. While a real device stays absent, each start waits in the
    ///   ring for it, a stopped one too (a stop pushes nothing and frees no
    ///   entry), so after as many starts as the ring holds a later send
    ///   answers `Err(Sent::Full)` until the device returns and drains them.
    /// - Either scope: `Err(Sent::Unknown)` for an unloaded bank, and
    ///   `Err(Sent::Full)` when the ring was full. Neither leaves a slot
    ///   claimed.
    pub fn start_loop(&self, sound: Sound, scope: Scope) -> Result<LoopId, Sent> {
        let proto = &self.shared.protocol;
        let st = proto.load_state();
        match scope {
            Scope::App => {
                if matches!(st, RunState::NoOutput | RunState::Closed) {
                    proto.stats.no_output.fetch_add(1, Ordering::Relaxed);
                    return Err(Sent::NoOutput);
                }
                let Some(bank_index) = proto.find_bank_index(sound.bank()) else {
                    proto.stats.unknown.fetch_add(1, Ordering::Relaxed);
                    return Err(Sent::Unknown);
                };
                let bank_addr = ::core::ptr::from_ref(sound.bank()) as usize as u64;
                proto.start_app_loop_with_state(st, bank_addr, sound.slot(), bank_index)
            }
            Scope::Always => {
                if st == RunState::Closed
                    || (st == RunState::NoOutput
                        && self.shared.never_outputs.load(Ordering::Relaxed))
                {
                    proto.stats.no_output.fetch_add(1, Ordering::Relaxed);
                    return Err(Sent::NoOutput);
                }
                let id = proto.claim_and_fence_always_loop()?;
                let Some(bank_index) = proto.find_bank_index(sound.bank()) else {
                    proto.release_loop_slot(id);
                    proto.stats.unknown.fetch_add(1, Ordering::Relaxed);
                    return Err(Sent::Unknown);
                };
                let bank_addr = ::core::ptr::from_ref(sound.bank()) as usize as u64;
                proto.push_always_loop_claimed(id, bank_addr, sound.slot(), bank_index)
            }
        }
    }

    /// Stops the loop identified by `id` (`Scope::App` or `Scope::Always`).
    /// Infallible; a stale id stops nothing.
    #[inline]
    pub fn stop_loop(&self, id: LoopId) {
        self.shared.protocol.release_loop_slot(id);
    }

    /// Stops every live loop of `scope`. Infallible; a no-op after `Audio` drop.
    #[inline]
    pub fn stop_loops(&self, scope: Scope) {
        match scope {
            Scope::App => self.shared.protocol.stop_all_app_loops(),
            Scope::Always => self.shared.protocol.stop_all_always_loops(),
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

    fn on_started(&mut self, proto: &Protocol, now_ns: u64) {
        let now = Instant::now();
        self.started_at_ns = now_ns;
        self.min_idle_start_ns = now_ns;
        self.idle_since = Some(now);
        self.last_activity_seq = proto.io_activity_seq.load(Ordering::Relaxed);
    }

    fn on_stop_aborted(&mut self, proto: &Protocol, now_ns: u64) {
        let now = Instant::now();
        self.min_idle_start_ns = now_ns;
        self.idle_since = Some(now);
        self.last_activity_seq = proto.io_activity_seq.load(Ordering::Relaxed);
    }

    fn on_stopped(&mut self) {
        self.idle_since = None;
    }
}

type ResampleResult = Result<[Option<Arc<PcmBank>>; MAX_BANKS], LoadError>;

struct ResampleJob {
    target_rate: u32,
    source_version: u64,
    result: Arc<Mutex<Option<ResampleResult>>>,
    done: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

fn spawn_resample_job(
    shared: &Arc<Shared>,
    target_rate: u32,
    on_resample: Option<Arc<dyn Fn(u32) + Send + Sync>>,
) -> Option<ResampleJob> {
    let (source_version, sources) = shared.banks.snapshot_sources();
    let result: Arc<Mutex<Option<ResampleResult>>> = Arc::new(Mutex::new(None));
    let done = Arc::new(AtomicBool::new(false));

    let w_result = Arc::clone(&result);
    let w_done = Arc::clone(&done);
    let w_shared = Arc::clone(shared);
    let handle = thread::Builder::new()
        .name("kui-audio-load".to_owned())
        .spawn(move || {
            let _ = set_current_thread_user_initiated();
            if let Some(hook) = on_resample {
                hook(target_rate);
            }
            let res = resample_snapshot(&sources, target_rate);
            *w_result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(res);
            w_done.store(true, Ordering::Release);
            w_shared.protocol.unpark_control();
        })
        .ok()?;

    Some(ResampleJob {
        target_rate,
        source_version,
        result,
        done,
        handle,
    })
}

struct PreparedRateSwap {
    target_rate: u32,
    source_version: u64,
    entries: [Option<Arc<PcmBank>>; MAX_BANKS],
}

#[derive(Default)]
struct RateSwapState {
    pending_rate: Option<u32>,
    job: Option<ResampleJob>,
    prepared: Option<PreparedRateSwap>,
    /// Last `(target_rate, source_version)` whose resample failed (e.g.
    /// `BankTooLarge` at a higher device rate or worker panic) so control
    /// settles instead of respawning in a spin loop.
    failed: Option<(u32, u64)>,
}

fn try_start_unit(
    shared: &Shared,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
) -> ControlStep {
    let proto = &shared.protocol;
    let banks = &shared.banks;
    let t0 = Instant::now();
    // Mark the unit starting BEFORE `Stopped -> Starting` is published so no
    // concurrent `unload` can reclaim a live table while a start/IO transition
    // is in flight.
    banks.mark_unit_starting();
    let step = proto.control_start(started, || backend.start());
    if step == ControlStep::Ok {
        proto.stats.record_start_ns(t0.elapsed().as_nanos() as u64);
        idle.on_started(proto, backend.now_ns());
    } else if !*started {
        banks.mark_unit_stopped();
    }
    step
}

/// Runs a forced restart (`Running -> Starting -> stop -> start -> Running`)
/// keeping the command ring and all voices intact (MT-D5 §2.4, §2.9, §5 AU-1c
/// test 11). Only increments `stats.stall_restarts` when `is_stall` is true.
/// Returns `true` if `RunState::Closed` was observed.
fn run_unit_restart(
    shared: &Shared,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
    is_stall: bool,
    reinit_rate: Option<u32>,
) -> bool {
    let proto = &shared.protocol;
    let banks = &shared.banks;
    match proto.control_begin_rate_swap() {
        ControlStep::Drop => return true,
        ControlStep::Retry => return false,
        ControlStep::Ok => {}
    }
    if *started {
        backend.stop();
        *started = false;
        banks.mark_unit_stopped();
        proto.stats.stops.fetch_add(1, Ordering::Relaxed);
    }
    if let Some(rate) = reinit_rate {
        backend.set_format_rate(rate);
    }
    banks.mark_unit_starting();
    proto.start_epoch.fetch_add(1, Ordering::Release);
    if backend.start().is_ok() {
        *started = true;
        proto.stats.starts.fetch_add(1, Ordering::Relaxed);
        if is_stall {
            proto.stats.stall_restarts.fetch_add(1, Ordering::Relaxed);
        }
        match proto.control_finish_rate_swap() {
            ControlStep::Drop => return true,
            ControlStep::Ok | ControlStep::Retry => {}
        }
        idle.on_started(proto, backend.now_ns());
    } else {
        banks.mark_unit_stopped();
        if proto.control_rate_swap_failed() == ControlStep::Drop {
            return true;
        }
        idle.on_stopped();
    }
    false
}

/// The first wait before a start that failed on a present, alive device is
/// retried (F-768); each retry doubles it, up to [`START_RETRY_CAP_NS`].
const START_RETRY_FIRST_NS: u64 = 100_000_000;
/// The longest wait between two start retries.
const START_RETRY_CAP_NS: u64 = 1_000_000_000;
/// The retries a failed start earns with nothing live wanted (100 + 200 +
/// 400 + 800 + 1000 ms): while `NoOutput` lasts every send is refused, so
/// without them one failed start would silence one-shot alerts on a device
/// that is fine. Past them the thread parks until a device notification or
/// a live want.
const START_RETRY_IDLE_TRIES: u32 = 5;

/// Backoff of the retries of a failed start (F-768), reset whenever the
/// state is not `NoOutput` and when a start the retries did not make has
/// failed.
#[derive(Default)]
struct StartRetry {
    /// Retries made since the reset.
    tries: u32,
    /// When the next retry is due, in `now_ns`'s domain.
    due_ns: Option<u64>,
    /// The last step parked with no timeout (no device, or the idle budget
    /// spent): no start has failed since, so the next try runs at once.
    parked: bool,
    /// `Protocol::start_epoch` at the last step: every start bumps it.
    epoch: u64,
    /// The last step asked for a retry, so a start since then is its own.
    asked: bool,
    /// `live_wanted()` at the last step: a live want that appears (an alarm,
    /// `hold_warm`, a window shown) retries at once.
    live: bool,
}

impl StartRetry {
    fn wait_ns(&self) -> u64 {
        (START_RETRY_FIRST_NS << self.tries.min(4)).min(START_RETRY_CAP_NS)
    }

    /// A fresh backoff that has seen `epoch` and `live`.
    fn fresh(epoch: u64, live: bool) -> Self {
        Self {
            epoch,
            live,
            ..Self::default()
        }
    }
}

/// `NoOutput`'s step (F-768). A start that failed on a device that is still
/// present and alive is retried after a backoff (100 ms, doubling, capped
/// at 1 s): for as long as something live is wanted (an `Always` loop is
/// live, an app loop is live with a window visible, or `hold_warm` is on),
/// and otherwise for [`START_RETRY_IDLE_TRIES`]. A start made elsewhere that
/// fails (a device that came back) earns fresh tries; a live want that
/// appears, or a wake after a park with no timeout, retries at once. With no
/// device, or the budget spent, the thread parks until a device
/// notification, a live want or the drop wakes it.
fn no_output_step(proto: &Protocol, backend: &mut dyn AudioBackend, retry: &mut StartRetry) {
    // Pairs with the wakers' store, `fence(SeqCst)`, state load. The case it
    // adds: a waker that read `Running`, before this thread stored
    // `NoOutput`, unparked no one; its want, stored before that read, is
    // seen here (with a fence on both sides, one of the two reads sees the
    // other's store). A waker that read `NoOutput` unparked this thread,
    // and the park token keeps that wake whether or not it came first.
    fence(Ordering::SeqCst);
    let epoch = proto.start_epoch.load(Ordering::Relaxed);
    let live = proto.live_wanted();
    if epoch != retry.epoch && !retry.asked {
        // A start the retries did not make has just failed, with `live` as
        // it is: 100 ms to the first try, and fresh tries.
        *retry = StartRetry::fresh(epoch, live);
    }
    retry.epoch = epoch;
    retry.asked = false;
    let appeared = live && !retry.live;
    retry.live = live;
    if !backend.start_retry_ready() {
        *retry = StartRetry {
            parked: true,
            ..StartRetry::fresh(epoch, live)
        };
        park_control(proto, None);
        return;
    }
    if !live && retry.tries >= START_RETRY_IDLE_TRIES {
        // Kept spent: a wake with nothing live wanted parks again.
        retry.due_ns = None;
        retry.parked = true;
        park_control(proto, None);
        return;
    }
    if retry.parked || appeared {
        // No start has failed since the park, or a live want just appeared
        // (one that arrives while another holds the retries waits for the
        // next due try): try now, uncounted, then back off afresh.
        *retry = StartRetry::fresh(epoch, live);
        retry.asked = true;
        backend.retry_start();
        return;
    }
    let now = backend.now_ns();
    let wait = retry.wait_ns();
    let due = *retry.due_ns.get_or_insert(now.saturating_add(wait));
    if now < due {
        park_control(proto, Some(Duration::from_nanos(due - now)));
        return;
    }
    retry.tries = retry.tries.saturating_add(1);
    retry.due_ns = None;
    retry.asked = true;
    // The device event it queues starts the unit at the loop's top.
    backend.retry_start();
}

#[inline]
fn park_control(proto: &Protocol, timeout: Option<Duration>) {
    match timeout {
        Some(dur) => thread::park_timeout(dur),
        None => thread::park(),
    }
    proto.control_wakes.fetch_add(1, Ordering::Relaxed);
}

fn run_stop_handshake(
    shared: &Shared,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
) -> bool {
    let proto = &shared.protocol;
    let banks = &shared.banks;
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
        match proto.control_poll_stopping(at_deadline, started, || {
            backend.stop();
            banks.mark_unit_stopped();
        }) {
            StopOutcome::WaitMore => {
                let rem = deadline.saturating_duration_since(Instant::now());
                thread::park_timeout(rem.min(poll_slice));
            }
            StopOutcome::Aborted => {
                idle.on_stop_aborted(proto, backend.now_ns());
                return false;
            }
            StopOutcome::Stopped => {
                idle.on_stopped();
                banks.reclaim_retired(proto);
                return false;
            }
            StopOutcome::RestartWanted => {
                idle.on_stopped();
                banks.reclaim_retired(proto);
                return try_start_unit(shared, backend, started, idle) == ControlStep::Drop;
            }
            StopOutcome::Drop => return true,
        }
    }
}

/// Outcome of trying to apply a [`PreparedRateSwap`] to the current run state.
enum ApplySwapOutcome {
    /// Control thread observed `RunState::Closed` and must exit to drop.
    Drop,
    /// Swap committed; `pending_rate` is satisfied.
    Committed,
    /// `source_version` changed; re-resample at `pending_rate`.
    StaleSources,
    /// Transient run state (`Starting`/`Stopping`/`Quiesced`); hold prepared
    /// entries and retry once the run state settles without re-resampling.
    Defer(PreparedRateSwap),
}

/// Applies a completed rate-change resample job according to the current run
/// state (MT-D5 §2.9).
fn apply_prepared_rate_swap(
    shared: &Shared,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
    prepared: PreparedRateSwap,
) -> ApplySwapOutcome {
    let proto = &shared.protocol;
    let banks = &shared.banks;

    // Avoid interrupting live output if `load`/`unload` already invalidated
    // this snapshot while the background worker was resampling.
    if banks.source_version() != prepared.source_version {
        return ApplySwapOutcome::StaleSources;
    }

    match proto.load_state() {
        RunState::Closed => ApplySwapOutcome::Drop,
        RunState::Stopped | RunState::NoOutput => {
            if !banks.commit_rate_swap(
                proto,
                prepared.target_rate,
                prepared.source_version,
                prepared.entries,
            ) {
                return ApplySwapOutcome::StaleSources;
            }
            backend.set_format_rate(prepared.target_rate);
            ApplySwapOutcome::Committed
        }
        RunState::Running => {
            match proto.control_begin_rate_swap() {
                ControlStep::Drop => return ApplySwapOutcome::Drop,
                ControlStep::Retry => return ApplySwapOutcome::Defer(prepared),
                ControlStep::Ok => {}
            }
            if *started {
                backend.stop();
                *started = false;
                banks.mark_unit_stopped();
                proto.stats.stops.fetch_add(1, Ordering::Relaxed);
            }

            let committed = banks.commit_rate_swap(
                proto,
                prepared.target_rate,
                prepared.source_version,
                prepared.entries,
            );
            if committed {
                backend.set_format_rate(prepared.target_rate);
            }

            banks.mark_unit_starting();
            let start_res = backend.start();
            if start_res.is_ok() {
                *started = true;
                proto.stats.starts.fetch_add(1, Ordering::Relaxed);
                match proto.control_finish_rate_swap() {
                    ControlStep::Drop => return ApplySwapOutcome::Drop,
                    ControlStep::Ok | ControlStep::Retry => {}
                }
                idle.on_started(proto, backend.now_ns());
                if committed {
                    ApplySwapOutcome::Committed
                } else {
                    ApplySwapOutcome::StaleSources
                }
            } else {
                banks.mark_unit_stopped();
                let should_drop = proto.control_rate_swap_failed() == ControlStep::Drop;
                idle.on_stopped();
                if should_drop {
                    ApplySwapOutcome::Drop
                } else if committed {
                    ApplySwapOutcome::Committed
                } else {
                    ApplySwapOutcome::StaleSources
                }
            }
        }
        RunState::Starting | RunState::Stopping | RunState::Quiesced => {
            ApplySwapOutcome::Defer(prepared)
        }
    }
}

/// Drains pending device events from `backend`, returning `true` if `Closed`
/// was observed and the control loop must exit to the drop path.
fn handle_device_events(
    shared: &Shared,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
    rate_state: &mut RateSwapState,
    last_device_event_ns: &mut u64,
    deferred_events: &mut VecDeque<DeviceEvent>,
) -> bool {
    let proto = &shared.protocol;
    let banks = &shared.banks;
    while let Some(ev) = backend.take_device_event() {
        deferred_events.push_back(ev);
    }
    while let Some(event) = deferred_events.pop_front() {
        *last_device_event_ns = backend.now_ns();
        match event {
            DeviceEvent::Lost => {
                if proto.control_device_lost(started, || {
                    backend.stop();
                    banks.mark_unit_stopped();
                }) == ControlStep::Drop
                {
                    return true;
                }
                idle.on_stopped();
                banks.reclaim_retired(proto);
            }
            DeviceEvent::Returned => match proto.control_device_returned() {
                DeviceReturnOutcome::Drop => return true,
                DeviceReturnOutcome::StartWanted => {
                    if try_start_unit(shared, backend, started, idle) == ControlStep::Drop {
                        return true;
                    }
                }
                DeviceReturnOutcome::Stopped | DeviceReturnOutcome::Unchanged => {}
            },
            DeviceEvent::RateChanged(new_rate) => {
                if new_rate > 0 && new_rate <= MAX_SAMPLE_RATE {
                    rate_state.pending_rate = Some(new_rate);
                    // A swap to this rate that failed on these banks stays
                    // settled (`drive_rate_resampler` re-arms it once they
                    // change): a start retry binds the device again about
                    // once a second and queues this event each time (F-768).
                    if rate_state.failed != Some((new_rate, banks.source_version())) {
                        rate_state.failed = None;
                    }
                    if rate_state
                        .prepared
                        .as_ref()
                        .is_some_and(|p| p.target_rate != new_rate)
                    {
                        rate_state.prepared = None;
                    }
                }
            }
            DeviceEvent::DeviceActivity => {}
            DeviceEvent::ServiceRestarted => {
                let rate = shared.banks.active_sample_rate.load(Ordering::Acquire);
                match proto.load_state() {
                    RunState::Running => {
                        if run_unit_restart(shared, backend, started, idle, false, Some(rate)) {
                            return true;
                        }
                    }
                    RunState::Stopped => {
                        backend.set_format_rate(rate);
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

/// Polls any active resample worker, applies any prepared swap when safe, and
/// dispatches a new worker if `pending_rate` differs from the active rate.
/// Returns `true` if `Closed` was observed.
fn drive_rate_resampler(
    shared: &Arc<Shared>,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
    rate_state: &mut RateSwapState,
) -> bool {
    // If a previously failed rate swap has a newer `source_version` (e.g. an
    // oversized bank was unloaded), re-arm it once.
    if let Some((failed_rate, failed_ver)) = rate_state.failed
        && shared.banks.source_version() != failed_ver
    {
        rate_state.failed = None;
        rate_state.pending_rate.get_or_insert(failed_rate);
    }

    if rate_state
        .job
        .as_ref()
        .is_some_and(|job| job.done.load(Ordering::Acquire))
        && let Some(job) = rate_state.job.take()
    {
        let _ = job.handle.join();
        let res = job
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if rate_state.pending_rate == Some(job.target_rate) {
            match res {
                Some(Ok(entries)) => {
                    rate_state.prepared = Some(PreparedRateSwap {
                        target_rate: job.target_rate,
                        source_version: job.source_version,
                        entries,
                    });
                }
                Some(Err(_)) | None => {
                    if shared.banks.source_version() == job.source_version {
                        rate_state.failed = Some((job.target_rate, job.source_version));
                        rate_state.pending_rate = None;
                    }
                }
            }
        }
    }

    if let Some(prepared) = rate_state.prepared.take() {
        let active = shared.banks.active_sample_rate.load(Ordering::Acquire);
        if rate_state.pending_rate == Some(prepared.target_rate) && prepared.target_rate != active {
            match apply_prepared_rate_swap(shared, backend, started, idle, prepared) {
                ApplySwapOutcome::Drop => return true,
                ApplySwapOutcome::Committed => {
                    rate_state.pending_rate = None;
                }
                ApplySwapOutcome::StaleSources => {}
                ApplySwapOutcome::Defer(held) => {
                    rate_state.prepared = Some(held);
                }
            }
        }
    }

    if let Some(target_rate) = rate_state.pending_rate {
        if target_rate == shared.banks.active_sample_rate.load(Ordering::Acquire) {
            rate_state.pending_rate = None;
            rate_state.prepared = None;
        } else if rate_state.job.is_none() && rate_state.prepared.is_none() {
            let cur_ver = shared.banks.source_version();
            if rate_state.failed == Some((target_rate, cur_ver)) {
                rate_state.pending_rate = None;
            } else {
                rate_state.job =
                    spawn_resample_job(shared, target_rate, backend.on_resample_hook());
            }
        }
    }
    false
}

/// Handles one control-thread iteration while `RunState::Running`, returning
/// `true` if `RunState::Closed` was observed and the control loop must exit.
fn handle_running_state(
    shared: &Shared,
    backend: &mut dyn AudioBackend,
    started: &mut bool,
    idle: &mut IdleTracker,
    idle_tail: Duration,
    last_device_event_ns: u64,
) -> bool {
    let proto = &shared.protocol;
    backend.on_running_wake(proto);
    let now = Instant::now();
    let now_ns = backend.now_ns();

    // MT-D5 §2.4: detect a stalled Running output (>= 500 ms since the later
    // of `last_entry_ns`, last device/rate/alive event, and start time) and
    // force a restart through `Starting`.
    let last_entry = proto.last_entry_ns.load(Ordering::Relaxed);
    let stall_anchor = last_entry.max(last_device_event_ns).max(idle.started_at_ns);
    let since_anchor_ns = now_ns.saturating_sub(stall_anchor);
    if since_anchor_ns >= STALL_THRESHOLD_NS {
        return run_unit_restart(shared, backend, started, idle, true, None);
    }
    let stall_rem = Duration::from_nanos(STALL_THRESHOLD_NS.saturating_sub(since_anchor_ns))
        .max(Duration::from_millis(1));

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
                ControlStep::Drop => return true,
                ControlStep::Retry => return false,
                ControlStep::Ok => {}
            }
            return run_stop_handshake(shared, backend, started, idle);
        }
        park_control(
            proto,
            Some(idle_tail.saturating_sub(elapsed).min(stall_rem)),
        );
    } else {
        idle.idle_since = None;
        if proto.hold_warm.0.load(Ordering::Acquire)
            || proto.loops_wanted()
            || proto.is_always_live()
        {
            idle.min_idle_start_ns = now_ns;
        }
        park_control(
            proto,
            Some(idle_tail.max(Duration::from_millis(1)).min(stall_rem)),
        );
    }
    false
}

fn run_control_thread(
    shared: Arc<Shared>,
    mut backend: Box<dyn AudioBackend>,
    idle_tail: Duration,
) {
    let _ = set_current_thread_user_interactive();
    backend.on_control_thread_start(thread::current());
    let proto = &shared.protocol;
    let banks = &shared.banks;
    let mut started = false;
    let mut idle = IdleTracker::new(proto.io_activity_seq.load(Ordering::Relaxed));
    let mut rate_state = RateSwapState::default();
    let mut last_device_event_ns = 0_u64;
    let mut deferred_events: VecDeque<DeviceEvent> = VecDeque::new();
    let mut start_retry = StartRetry::default();

    loop {
        if handle_device_events(
            &shared,
            &mut *backend,
            &mut started,
            &mut idle,
            &mut rate_state,
            &mut last_device_event_ns,
            &mut deferred_events,
        ) {
            break;
        }

        if drive_rate_resampler(
            &shared,
            &mut *backend,
            &mut started,
            &mut idle,
            &mut rate_state,
        ) {
            break;
        }
        if rate_state.prepared.is_some()
            && matches!(
                proto.load_state(),
                RunState::Stopped | RunState::NoOutput | RunState::Running
            )
        {
            continue;
        }

        banks.reclaim_retired(proto);

        let state = proto.load_state();
        if state != RunState::NoOutput {
            start_retry = StartRetry::default();
        }
        match state {
            RunState::Closed => break,
            RunState::NoOutput => no_output_step(proto, &mut *backend, &mut start_retry),
            RunState::Stopped => {
                if proto.wanted() {
                    if try_start_unit(&shared, &mut *backend, &mut started, &mut idle)
                        == ControlStep::Drop
                    {
                        break;
                    }
                } else {
                    park_control(proto, None);
                    fence(Ordering::SeqCst);
                }
            }
            RunState::Starting => thread::yield_now(),
            RunState::Running => {
                if handle_running_state(
                    &shared,
                    &mut *backend,
                    &mut started,
                    &mut idle,
                    idle_tail,
                    last_device_event_ns,
                ) {
                    break;
                }
            }
            RunState::Stopping | RunState::Quiesced => {
                match proto.control_poll_stopping(true, &mut started, || {
                    backend.stop();
                    banks.mark_unit_stopped();
                }) {
                    StopOutcome::Drop => break,
                    StopOutcome::Aborted => idle.on_stop_aborted(proto, backend.now_ns()),
                    StopOutcome::Stopped | StopOutcome::RestartWanted | StopOutcome::WaitMore => {
                        idle.on_stopped();
                        banks.reclaim_retired(proto);
                    }
                }
            }
        }
    }

    if let Some(job) = rate_state.job.take() {
        let _ = job.handle.join();
    }

    proto.control_drop_path(&mut started, |was_started| {
        if was_started {
            backend.stop();
        }
        banks.mark_unit_stopped();
        backend.dispose();
    });
    banks.reclaim_retired(proto);
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use super::{
        AudioBackend, DeviceEvent, Protocol, START_RETRY_CAP_NS, START_RETRY_IDLE_TRIES,
        StartRetry, no_output_step,
    };
    use crate::state::RunState;
    use crate::sync::Ordering;

    const MS: u64 = 1_000_000;

    #[test]
    fn start_retry_waits_double_from_100_ms_up_to_a_1_s_cap() {
        let wait_ms = |tries| {
            StartRetry {
                tries,
                ..StartRetry::default()
            }
            .wait_ns()
                / MS
        };
        let waits: Vec<u64> = (0..8).map(wait_ms).collect();
        assert_eq!(waits, [100, 200, 400, 800, 1000, 1000, 1000, 1000]);
        let last = StartRetry {
            tries: u32::MAX,
            ..StartRetry::default()
        };
        assert_eq!(last.wait_ns(), START_RETRY_CAP_NS);
    }

    /// A backend whose start always fails, on a scripted clock.
    struct StepBackend {
        now_ns: u64,
        ready: bool,
        retries: u32,
    }

    impl AudioBackend for StepBackend {
        fn start(&mut self) -> Result<(), ()> {
            Err(())
        }
        fn stop(&mut self) {}
        fn dispose(&mut self) {}
        fn now_ns(&self) -> u64 {
            self.now_ns
        }
        fn buffer_period(&self) -> Duration {
            Duration::from_millis(3)
        }
        fn take_device_event(&mut self) -> Option<DeviceEvent> {
            None
        }
        fn start_retry_ready(&mut self) -> bool {
            self.ready
        }
        fn retry_start(&mut self) {
            self.retries += 1;
        }
    }

    /// Runs one step with a park token already set, so a park returns at
    /// once; returns whether it parked.
    fn step(proto: &Protocol, backend: &mut StepBackend, retry: &mut StartRetry) -> bool {
        thread::current().unpark();
        let wakes = proto.control_wakes.load(Ordering::Relaxed);
        let retries = backend.retries;
        no_output_step(proto, backend, retry);
        if backend.retries != retries {
            // The retry's device event starts the unit at the loop's top,
            // and that start fails.
            failed_start(proto);
        }
        // Drop a token the step left unused.
        thread::park_timeout(Duration::ZERO);
        proto.control_wakes.load(Ordering::Relaxed) != wakes
    }

    /// A start fails: the loop's own (at `Stopped`), a device return's, or a
    /// retry's.
    fn failed_start(proto: &Protocol) {
        proto.start_epoch.fetch_add(1, Ordering::Release);
    }

    /// `NoOutput` just after a failed start.
    fn no_output() -> (Protocol, StepBackend, StartRetry) {
        let proto = Protocol::new(4, RunState::NoOutput);
        let backend = StepBackend {
            now_ns: 1_000 * MS,
            ready: true,
            retries: 0,
        };
        failed_start(&proto);
        (proto, backend, StartRetry::default())
    }

    #[test]
    fn a_live_want_retries_at_each_due_time_and_not_before() {
        let (proto, mut backend, mut retry) = no_output();
        proto.set_hold_warm(true);
        let mut at = backend.now_ns;
        for wait in [100, 200, 400, 800, 1000, 1000] {
            assert!(step(&proto, &mut backend, &mut retry), "parks until due");
            backend.now_ns = at + (wait - 1) * MS;
            assert!(step(&proto, &mut backend, &mut retry), "{wait} ms not yet");
            let before = backend.retries;
            backend.now_ns = at + wait * MS;
            assert!(!step(&proto, &mut backend, &mut retry), "due: no park");
            assert_eq!(backend.retries, before + 1, "retried at {wait} ms");
            at = backend.now_ns;
        }
    }

    #[test]
    fn with_nothing_live_the_retries_stop_after_the_idle_budget() {
        let (proto, mut backend, mut retry) = no_output();
        for _ in 0..START_RETRY_IDLE_TRIES {
            step(&proto, &mut backend, &mut retry);
            backend.now_ns += START_RETRY_CAP_NS;
            assert!(!step(&proto, &mut backend, &mut retry));
        }
        assert_eq!(backend.retries, START_RETRY_IDLE_TRIES);
        for _ in 0..3 {
            backend.now_ns += 10 * START_RETRY_CAP_NS;
            assert!(step(&proto, &mut backend, &mut retry), "spent: parks");
        }
        assert_eq!(backend.retries, START_RETRY_IDLE_TRIES, "and stays spent");

        // A live want after the park retries at once, then backs off afresh.
        proto.set_hold_warm(true);
        assert!(!step(&proto, &mut backend, &mut retry), "at once");
        assert_eq!(backend.retries, START_RETRY_IDLE_TRIES + 1);
        assert!(step(&proto, &mut backend, &mut retry));
        backend.now_ns += 100 * MS;
        assert!(!step(&proto, &mut backend, &mut retry), "then 100 ms");
        assert_eq!(backend.retries, START_RETRY_IDLE_TRIES + 2);
    }

    #[test]
    fn with_no_device_it_parks_and_a_device_later_earns_fresh_tries() {
        let (proto, mut backend, mut retry) = no_output();
        proto.set_hold_warm(true);
        backend.ready = false;
        for _ in 0..3 {
            backend.now_ns += 10 * START_RETRY_CAP_NS;
            assert!(step(&proto, &mut backend, &mut retry), "no device: parks");
        }
        assert_eq!(backend.retries, 0);
        backend.ready = true;
        assert!(!step(&proto, &mut backend, &mut retry), "a device: at once");
        assert_eq!(backend.retries, 1);
    }

    #[test]
    fn a_device_return_whose_start_fails_waits_100_ms_not_at_once() {
        let (proto, mut backend, mut retry) = no_output();
        proto.set_hold_warm(true);
        backend.ready = false;
        assert!(step(&proto, &mut backend, &mut retry), "no device: parks");
        // The device returns; its notification's start fails.
        backend.ready = true;
        failed_start(&proto);
        assert!(
            step(&proto, &mut backend, &mut retry),
            "no second start now"
        );
        assert_eq!(backend.retries, 0);
        backend.now_ns += 100 * MS;
        assert!(!step(&proto, &mut backend, &mut retry), "100 ms on");
        assert_eq!(backend.retries, 1);
    }

    #[test]
    fn a_start_that_fails_elsewhere_after_the_budget_is_spent_earns_fresh_tries() {
        let (proto, mut backend, mut retry) = no_output();
        for _ in 0..START_RETRY_IDLE_TRIES {
            step(&proto, &mut backend, &mut retry);
            backend.now_ns += START_RETRY_CAP_NS;
            step(&proto, &mut backend, &mut retry);
        }
        backend.now_ns += START_RETRY_CAP_NS;
        assert!(step(&proto, &mut backend, &mut retry), "spent: parks");
        // A device change's start fails, minutes later.
        backend.now_ns += 60_000 * MS;
        failed_start(&proto);
        for _ in 0..START_RETRY_IDLE_TRIES {
            assert!(step(&proto, &mut backend, &mut retry), "waits first");
            backend.now_ns += START_RETRY_CAP_NS;
            assert!(!step(&proto, &mut backend, &mut retry), "then retries");
        }
        assert_eq!(backend.retries, 2 * START_RETRY_IDLE_TRIES);
        backend.now_ns += START_RETRY_CAP_NS;
        assert!(step(&proto, &mut backend, &mut retry), "spent again");
        assert_eq!(backend.retries, 2 * START_RETRY_IDLE_TRIES);
    }

    #[test]
    fn a_live_want_that_appears_during_the_idle_retries_retries_at_once() {
        let (proto, mut backend, mut retry) = no_output();
        step(&proto, &mut backend, &mut retry);
        backend.now_ns += 100 * MS;
        assert!(!step(&proto, &mut backend, &mut retry));
        assert!(step(&proto, &mut backend, &mut retry), "200 ms armed");
        backend.now_ns += 50 * MS;
        proto.set_hold_warm(true);
        assert!(
            !step(&proto, &mut backend, &mut retry),
            "the alarm: at once"
        );
        assert_eq!(backend.retries, 2);
        assert!(step(&proto, &mut backend, &mut retry), "afresh: 100 ms");
        backend.now_ns += 99 * MS;
        assert!(step(&proto, &mut backend, &mut retry));
        backend.now_ns += MS;
        assert!(!step(&proto, &mut backend, &mut retry));
        assert_eq!(backend.retries, 3);
    }
}

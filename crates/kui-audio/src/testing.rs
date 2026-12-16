//! Deterministic headless test harness (`FakeOutput`) and mixer comparison
//! hooks (MT-D5 §2.1, §2.5, §5).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kui_frame::timings::stamp_ns;

use crate::core::{AudioCore, RenderResult};
use crate::platform::{
    FLAG_DEFAULT_DEVICE, FLAG_DEVICE_ALIVE, FLAG_RATE_CHANGED, FLAG_SERVICE_RESTARTED, HalBackend,
    HalClient, ListenerSignals,
};
use crate::state::{ControlStep, DeviceReturnOutcome, OutputLatency, RunState, StopOutcome};
use crate::{Audio, AudioBackend, AudioConfig, AudioError, DeviceEvent, Shared};

#[cfg(target_arch = "aarch64")]
pub use crate::mixer::{clamp_neon, mix_add_neon, mix_add_ramp_neon};
pub use crate::mixer::{clamp_scalar, mix_add_ramp_scalar, mix_add_scalar};
#[cfg(target_os = "macos")]
pub use crate::platform::macos::{MacosTimingSnapshot, StopBarrierReport};
pub use crate::platform::{UiSoundPref, interpret_ui_sound_pref};

/// Configuration for [`FakeOutput`].
pub struct FakeOutputConfig {
    /// Sample rate in Hz (default 48,000).
    pub sample_rate: u32,
    /// Scripted output latency in nanoseconds (default 0).
    pub out_latency_ns: u64,
    /// Start in `RunState::NoOutput` (default `false`: starts `Stopped`).
    pub initial_no_output: bool,
    /// Optional hook invoked inside `start()` on the control thread (for
    /// testing drop racing a blocked start).
    pub on_start: Option<Box<dyn Fn() + Send>>,
    /// Optional hook invoked on the rate-change resample worker thread before
    /// resampling finishes (for deterministic concurrency tests).
    pub on_resample: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    /// Optional scripted monotonic clock (stamp-domain ns) used by the control
    /// thread for deterministic stall-restart testing (MT-D5 §5 AU-1c test 11).
    pub scripted_clock: Option<Arc<AtomicU64>>,
}

impl Default for FakeOutputConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            out_latency_ns: 0,
            initial_no_output: false,
            on_start: None,
            on_resample: None,
            scripted_clock: None,
        }
    }
}

/// Bit 31: `stop()` is in progress (blocks new callbacks until active == 0).
const GATE_STOPPING: u32 = 1 << 31;
/// Bit 30: `Audio` is dropping / disposed (permanently blocks new callbacks).
const GATE_DISPOSED: u32 = 1 << 30;
/// Bit 29: Output unit is stopped (blocks callbacks until `start()` /
/// `manual_start()` runs, matching real AUHAL where no render callback fires
/// while the unit is stopped).
const GATE_STOPPED: u32 = 1 << 29;
/// Mask of any gate bit that blocks a new callback from entering.
const GATE_BLOCKED: u32 = GATE_STOPPING | GATE_DISPOSED | GATE_STOPPED;
/// Low 29 bits: number of in-flight `drive_callback_into` calls.
const GATE_ACTIVE_MASK: u32 = !GATE_BLOCKED;

struct FakeShared {
    started: AtomicBool,
    disposed: AtomicBool,
    callback_gate: AtomicU32,
    sample_rate: AtomicU32,
    out_latency_ns: AtomicU64,
    buffer_frames: AtomicU32,
    pending_events: Mutex<VecDeque<DeviceEvent>>,
}

struct CallbackGuard<'a> {
    fake: &'a FakeShared,
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.fake.callback_gate.fetch_sub(1, Ordering::Release);
    }
}

impl FakeShared {
    fn new(config: AudioConfig, fake_cfg: &FakeOutputConfig) -> Self {
        Self {
            started: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
            callback_gate: AtomicU32::new(GATE_STOPPED),
            sample_rate: AtomicU32::new(fake_cfg.sample_rate.max(1)),
            out_latency_ns: AtomicU64::new(fake_cfg.out_latency_ns),
            buffer_frames: AtomicU32::new(config.frames.max(1)),
            pending_events: Mutex::new(VecDeque::new()),
        }
    }

    /// Marks the fake unit running and opens the callback gate (preserving
    /// `GATE_DISPOSED` / `GATE_STOPPING` if set).
    fn mark_started(&self) {
        self.started.store(true, Ordering::Release);
        self.callback_gate
            .fetch_and(!GATE_STOPPED, Ordering::AcqRel);
    }

    /// Enters an IO callback without allocating; returns `None` while stopped,
    /// during a stop barrier, or once permanently disposed.
    #[inline]
    fn try_enter_callback(&self) -> Option<CallbackGuard<'_>> {
        let mut cur = self.callback_gate.load(Ordering::Acquire);
        loop {
            if (cur & GATE_BLOCKED) != 0 {
                return None;
            }
            match self.callback_gate.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(CallbackGuard { fake: self }),
                Err(actual) => cur = actual,
            }
        }
    }

    /// Mirrors `AudioOutputUnitStop`'s barrier: closes the callback gate
    /// (`GATE_STOPPED`), prevents new callbacks from entering, and waits for
    /// any in-flight callback to finish before the control/drop thread touches
    /// `Ring::pop` or reclaims stopped-mode bank tables.
    fn stop_barrier(&self, permanent: bool) {
        let flag = if permanent {
            GATE_DISPOSED | GATE_STOPPED
        } else {
            GATE_STOPPING | GATE_STOPPED
        };
        self.callback_gate.fetch_or(flag, Ordering::AcqRel);
        while (self.callback_gate.load(Ordering::Acquire) & GATE_ACTIVE_MASK) != 0 {
            std::hint::spin_loop();
            std::thread::yield_now();
        }
        if !permanent {
            // Keep `GATE_STOPPED` set until the next `start()` / `manual_start()`.
            self.callback_gate
                .fetch_and(!GATE_STOPPING, Ordering::Release);
        }
    }
}

struct FakeBackend {
    fake: Arc<FakeShared>,
    on_start: Option<Box<dyn Fn() + Send>>,
    on_resample: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    scripted_clock: Option<Arc<AtomicU64>>,
}

impl AudioBackend for FakeBackend {
    fn initial_sample_rate(&self) -> u32 {
        self.fake.sample_rate.load(Ordering::Acquire).max(1)
    }

    fn start(&mut self) -> Result<(), ()> {
        if let Some(hook) = &self.on_start {
            hook();
        }
        self.fake.mark_started();
        Ok(())
    }

    fn stop(&mut self) {
        self.fake.started.store(false, Ordering::Release);
        self.fake.stop_barrier(false);
    }

    fn dispose(&mut self) {
        self.fake.stop_barrier(true);
        self.fake.disposed.store(true, Ordering::Release);
    }

    fn set_format_rate(&mut self, sample_rate: u32) {
        self.fake
            .sample_rate
            .store(sample_rate.max(1), Ordering::Release);
    }

    fn on_resample_hook(&self) -> Option<Arc<dyn Fn(u32) + Send + Sync>> {
        self.on_resample.clone()
    }

    fn now_ns(&self) -> u64 {
        self.scripted_clock
            .as_ref()
            .map_or_else(|| stamp_ns(Instant::now()), |c| c.load(Ordering::Acquire))
    }

    fn buffer_period(&self) -> Duration {
        let frames = u64::from(self.fake.buffer_frames.load(Ordering::Relaxed).max(1));
        let rate = u64::from(self.fake.sample_rate.load(Ordering::Relaxed).max(1));
        let ns = (u128::from(frames) * 1_000_000_000 / u128::from(rate)) as u64;
        Duration::from_nanos(ns.max(1))
    }

    fn take_device_event(&mut self) -> Option<DeviceEvent> {
        self.fake
            .pending_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
    }
}

/// Deterministic platform-free output device for headless tests and benchmarks.
pub struct FakeOutput {
    shared: Arc<Shared>,
    fake: Arc<FakeShared>,
    core: AudioCore,
    frames: usize,
    /// Optional positive-control allocation hook triggered once per callback.
    plant_alloc: bool,
}

impl FakeOutput {
    /// Opens an [`Audio`] instance backed by `FakeOutput` with a live control
    /// thread.
    pub fn open(
        config: AudioConfig,
        fake_cfg: FakeOutputConfig,
    ) -> Result<(Audio, Self), AudioError> {
        let initial = if fake_cfg.initial_no_output {
            RunState::NoOutput
        } else {
            RunState::Stopped
        };
        let fake = Arc::new(FakeShared::new(config, &fake_cfg));
        let backend = FakeBackend {
            fake: Arc::clone(&fake),
            on_start: fake_cfg.on_start,
            on_resample: fake_cfg.on_resample,
            scripted_clock: fake_cfg.scripted_clock,
        };
        let audio = Audio::open_with_backend(config, initial, Box::new(backend))?;
        let out = Self {
            shared: Arc::clone(&audio.shared),
            fake,
            core: AudioCore::new(fake_cfg.sample_rate.max(1)),
            frames: config.frames as usize,
            plant_alloc: false,
        };
        Ok((audio, out))
    }

    /// Opens an [`Audio`] instance without spawning a control thread so tests
    /// can step control transitions (`control_begin_stop`,
    /// `control_poll_stopping`, etc.) in deterministic lockstep with callbacks.
    pub fn open_manual(
        config: AudioConfig,
        fake_cfg: FakeOutputConfig,
    ) -> Result<(Audio, Self), AudioError> {
        let initial = if fake_cfg.initial_no_output {
            RunState::NoOutput
        } else {
            RunState::Stopped
        };
        let fake = Arc::new(FakeShared::new(config, &fake_cfg));
        let drop_fake = Arc::clone(&fake);
        let audio = Audio::open_manual(
            config,
            initial,
            fake_cfg.sample_rate.max(1),
            Box::new(move || {
                drop_fake.started.store(false, Ordering::Release);
                drop_fake.stop_barrier(true);
                drop_fake.disposed.store(true, Ordering::Release);
            }),
        )?;
        let out = Self {
            shared: Arc::clone(&audio.shared),
            fake,
            core: AudioCore::new(fake_cfg.sample_rate.max(1)),
            frames: config.frames as usize,
            plant_alloc: false,
        };
        Ok((audio, out))
    }

    /// Enables or disables the positive-control planted allocation inside
    /// [`Self::drive_callback_into`].
    pub fn set_plant_alloc(&mut self, on: bool) {
        self.plant_alloc = on;
    }

    /// Updates the scripted output latency in nanoseconds.
    pub fn set_out_latency_ns(&self, ns: u64) {
        self.fake.out_latency_ns.store(ns, Ordering::Relaxed);
    }

    /// Updates the scripted sample rate in Hz (manual/immediate helper).
    pub fn set_sample_rate(&mut self, rate: u32) {
        let rate = rate.max(1);
        self.fake.sample_rate.store(rate, Ordering::Release);
        self.shared
            .banks
            .active_sample_rate
            .store(rate, Ordering::Release);
        self.core.set_sample_rate(rate);
    }

    /// Requests an asynchronous sample-rate change handled by the background
    /// resample worker and control-thread forced-stop swap (MT-D5 §2.9).
    pub fn request_rate_change(&self, new_rate: u32) {
        self.fake
            .pending_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(DeviceEvent::RateChanged(new_rate));
        self.shared.protocol.unpark_control();
    }

    /// Active output sample rate currently installed on the backend.
    pub fn current_sample_rate(&self) -> u32 {
        self.fake.sample_rate.load(Ordering::Acquire)
    }

    /// Waits up to `timeout` for the backend's active sample rate to reach
    /// `target_rate`.
    pub fn wait_until_sample_rate(&self, target_rate: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.current_sample_rate() == target_rate {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.current_sample_rate() == target_rate
    }

    /// Number of retired `BankTable` generations currently awaiting IO
    /// acknowledgement before reclamation.
    pub fn retired_table_count(&self) -> usize {
        self.shared.banks.retired_table_count()
    }

    /// Active `BankTable` generation number.
    pub fn bank_table_generation(&self) -> u64 {
        self.shared.banks.current_generation()
    }

    /// Triggers retired-table reclamation explicitly (useful in `open_manual`
    /// tests that have no background control thread).
    pub fn reclaim_retired_banks(&self) {
        self.shared.banks.reclaim_retired(&self.shared.protocol);
    }

    /// Toggles the UI-sound preference flag (affects `Source::Feel` only).
    pub fn set_ui_sound_enabled(&self, enabled: bool) {
        self.shared
            .protocol
            .ui_sound_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Simulates a device loss (`false`) or device return (`true`) and wakes
    /// the control thread.
    pub fn set_device_alive(&self, alive: bool) {
        let ev = if alive {
            DeviceEvent::Returned
        } else {
            DeviceEvent::Lost
        };
        self.fake
            .pending_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(ev);
        self.shared.protocol.unpark_control();
    }

    /// Whether the fake output backend is currently started.
    pub fn is_started(&self) -> bool {
        self.fake.started.load(Ordering::Acquire)
    }

    /// Whether the fake output backend was disposed on drop.
    pub fn is_disposed(&self) -> bool {
        self.fake.disposed.load(Ordering::Acquire)
    }

    /// Current seven-value run state.
    pub fn run_state(&self) -> RunState {
        self.shared.protocol.load_state()
    }

    /// Drives one IO callback into caller-owned stereo buffers (zero
    /// allocations unless [`Self::set_plant_alloc`] is enabled).
    pub fn drive_callback_into(
        &mut self,
        entry_ns: u64,
        buf_hw_ns: u64,
        valid: bool,
        left: &mut [f32],
        right: &mut [f32],
    ) -> RenderResult {
        if self.plant_alloc {
            let _ = std::hint::black_box(Box::new(1_u8));
        }
        let frames = left.len().min(right.len());
        let Some(_guard) = self.fake.try_enter_callback() else {
            if let Some(out_l) = left.get_mut(..frames) {
                out_l.fill(0.0);
            }
            if let Some(out_r) = right.get_mut(..frames) {
                out_r.fill(0.0);
            }
            return RenderResult {
                is_silence: true,
                active_voices: 0,
                drained: 0,
            };
        };
        let latency = self.fake.out_latency_ns.load(Ordering::Relaxed);
        self.core.render(
            &self.shared,
            entry_ns,
            buf_hw_ns,
            valid,
            latency,
            frames,
            left,
            right,
        )
    }

    /// Convenience helper allocating stereo buffers of `self.frames` samples.
    pub fn drive_callback(
        &mut self,
        entry_ns: u64,
        buf_hw_ns: u64,
        valid: bool,
    ) -> (Vec<f32>, Vec<f32>, RenderResult) {
        let mut left = vec![0.0_f32; self.frames];
        let mut right = vec![0.0_f32; self.frames];
        let res = self.drive_callback_into(entry_ns, buf_hw_ns, valid, &mut left, &mut right);
        (left, right, res)
    }

    /// Waits up to `timeout` for the run state to reach `target`.
    pub fn wait_until_state(&self, target: RunState, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.run_state() == target {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.run_state() == target
    }

    /// Manual control step (for [`Self::open_manual`]): transition
    /// `Stopped -> Starting -> Running`.
    pub fn manual_start(&self) -> bool {
        let mut started = self.is_started();
        let fake = &self.fake;
        let banks = &self.shared.banks;
        banks.mark_unit_starting();
        let step = self.shared.protocol.control_start(&mut started, || {
            fake.mark_started();
            Ok(())
        });
        if step != ControlStep::Ok && !started {
            banks.mark_unit_stopped();
        }
        step == ControlStep::Ok
    }

    /// Manual control step: initiate `Running -> Stopping`.
    pub fn manual_begin_stop(&self) -> bool {
        self.shared.protocol.control_begin_stop() == ControlStep::Ok
    }

    /// Manual control step: poll `Stopping` / `Quiesced` (with `at_deadline`),
    /// returning `true` if the unit stopped.
    pub fn manual_poll_stopping(&self, at_deadline: bool) -> bool {
        let mut started = self.is_started();
        let fake = &self.fake;
        let banks = &self.shared.banks;
        let out = self
            .shared
            .protocol
            .control_poll_stopping(at_deadline, &mut started, || {
                fake.started.store(false, Ordering::Release);
                fake.stop_barrier(false);
                banks.mark_unit_stopped();
            });
        let stopped = matches!(out, StopOutcome::Stopped | StopOutcome::RestartWanted);
        if stopped {
            banks.reclaim_retired(&self.shared.protocol);
        }
        stopped
    }

    /// Manual control step: simulate device lost -> `NoOutput`.
    pub fn manual_device_lost(&self) {
        let mut started = self.is_started();
        let fake = &self.fake;
        let banks = &self.shared.banks;
        let _ = self.shared.protocol.control_device_lost(&mut started, || {
            fake.started.store(false, Ordering::Release);
            fake.stop_barrier(false);
            banks.mark_unit_stopped();
        });
        banks.reclaim_retired(&self.shared.protocol);
    }

    /// Simulates a device/rate/alive notification arriving on the control
    /// thread without changing the current run state or sample rate (for
    /// verifying stall-restart suppression within 300 ms of a device event).
    pub fn inject_device_activity(&self) {
        self.fake
            .pending_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(DeviceEvent::DeviceActivity);
        self.shared.protocol.unpark_control();
    }

    /// Explicitly wakes the control thread (for deterministic scripted-clock
    /// stall-restart tests).
    pub fn wake_control(&self) {
        self.shared.protocol.unpark_control();
    }

    /// Manual control step: simulate device return `NoOutput -> Stopped` (and
    /// start if wanted).
    pub fn manual_device_returned(&self) -> bool {
        match self.shared.protocol.control_device_returned() {
            DeviceReturnOutcome::StartWanted => self.manual_start(),
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Fake CoreAudio HAL property source (MT-D5 §5 AU-1c tests 5 and 6)
// ---------------------------------------------------------------------------

/// Scripted hardware device properties for [`FakePropertySource`].
#[derive(Clone, Copy, Debug)]
pub struct FakeDeviceSpec {
    pub id: u32,
    pub alive: bool,
    pub sample_rate: u32,
    pub buffer_frames: u32,
    pub latency: OutputLatency,
}

impl Default for FakeDeviceSpec {
    fn default() -> Self {
        Self {
            id: 1,
            alive: true,
            sample_rate: 48_000,
            buffer_frames: 128,
            latency: OutputLatency {
                device_ns: 1_000_000,
                stream_ns: 500_000,
                unit_ns: 0,
                safety_offset_ns: 250_000,
                out_latency_ns: 1_500_000,
                buffer_frames: 128,
                sample_rate: 48_000,
            },
        }
    }
}

/// One HAL call the fake backend saw, in order ([`FakePropertySource::hal_calls`]).
#[derive(Clone, Copy, Debug)]
pub enum HalCall {
    /// `AudioOutputUnitStart`: whether it landed, and when.
    Start {
        /// The start landed.
        ok: bool,
        /// When the backend made it.
        at: Instant,
    },
    /// A `SleepingIsAllowed` write of this value, landed or not.
    SleepingWrite(bool),
}

struct FakeHalState {
    default_device: Option<u32>,
    devices: BTreeMap<u32, FakeDeviceSpec>,
    ui_sounds_pref: Option<UiSoundPref>,
    system_listener_regs: usize,
    device_attaches: BTreeMap<u32, usize>,
    device_detaches: BTreeMap<u32, usize>,
    buffer_requests: BTreeMap<u32, usize>,
    latency_reads: BTreeMap<u32, usize>,
    /// `set_sleeping_is_allowed` calls, landed or not.
    sleeping_writes: usize,
    last_sleeping_allowed: Option<bool>,
    /// `set_sleeping_is_allowed` fails (the HAL refuses the write).
    sleeping_write_fails: bool,
    ui_sound_reads: usize,
    /// `HalClient::ui_sound_reread_ns`; `None` keeps the product's.
    ui_sound_reread_ns: Option<u64>,
    applied_rates: Vec<u32>,
    on_resample: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    /// `start_unit` fails (as `AudioOutputUnitStart` can).
    start_fails: bool,
    /// The next this many `start_unit` calls fail.
    start_fails_next: u32,
    /// `start_unit` calls, failed or not.
    start_calls: usize,
    /// The `start_unit` calls (counted from 1) that fail.
    fail_start_calls: BTreeSet<usize>,
    /// Starts and `SleepingIsAllowed` writes, in order.
    hal_calls: Vec<HalCall>,
}

struct FakeHalShared {
    state: Mutex<FakeHalState>,
    signals: ListenerSignals,
    gate: FakeShared,
    /// [`FakePropertySource::open_scripted`]'s clock; `None` reads the real
    /// one.
    scripted_clock: Option<Arc<AtomicU64>>,
}

struct FakeHal {
    shared: Arc<FakeHalShared>,
}

impl HalClient for FakeHal {
    fn take_listener_flags(&mut self) -> u32 {
        self.shared.signals.take_flags()
    }

    fn now_ns(&self) -> u64 {
        self.shared
            .scripted_clock
            .as_ref()
            .map_or_else(|| stamp_ns(Instant::now()), |c| c.load(Ordering::Acquire))
    }

    fn on_resample_hook(&self) -> Option<Arc<dyn Fn(u32) + Send + Sync>> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_resample
            .clone()
    }

    fn default_output_device(&self) -> Option<u32> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .default_device
    }

    fn device_is_alive(&self, device: u32) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .devices
            .get(&device)
            .is_some_and(|d| d.alive)
    }

    fn nominal_sample_rate(&self, device: u32) -> Option<u32> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .devices
            .get(&device)
            .map(|d| d.sample_rate)
    }

    fn request_buffer_frames(&mut self, device: u32, wanted: u32) -> u32 {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *st.buffer_requests.entry(device).or_insert(0) += 1;
        st.devices
            .get(&device)
            .map_or(wanted, |d| d.buffer_frames)
            .max(1)
    }

    fn read_latency(&self, device: u32, sample_rate: u32, buffer_frames: u32) -> OutputLatency {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *st.latency_reads.entry(device).or_insert(0) += 1;
        let mut lat = st
            .devices
            .get(&device)
            .map(|d| d.latency)
            .unwrap_or_default();
        lat.sample_rate = sample_rate;
        lat.buffer_frames = buffer_frames;
        self.shared
            .gate
            .out_latency_ns
            .store(lat.out_latency_ns, Ordering::Release);
        lat
    }

    fn register_system_listeners(&mut self) {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .system_listener_regs += 1;
    }

    fn attach_device_listeners(&mut self, device: u32) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *st.device_attaches.entry(device).or_insert(0) += 1;
    }

    fn detach_device_listeners(&mut self, device: u32) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *st.device_detaches.entry(device).or_insert(0) += 1;
    }

    fn set_sleeping_is_allowed(&mut self, allowed: bool) -> bool {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.sleeping_writes += 1;
        st.hal_calls.push(HalCall::SleepingWrite(allowed));
        if st.sleeping_write_fails {
            return false;
        }
        st.last_sleeping_allowed = Some(allowed);
        true
    }

    fn read_ui_sounds(&self) -> bool {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.ui_sound_reads += 1;
        interpret_ui_sound_pref(st.ui_sounds_pref)
    }

    fn ui_sound_reread_ns(&self) -> u64 {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ui_sound_reread_ns
            .unwrap_or(crate::platform::UI_SOUND_REREAD_NS)
    }

    fn apply_stream_format(&mut self, sample_rate: u32) -> Result<(), ()> {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.applied_rates.push(sample_rate);
        self.shared
            .gate
            .sample_rate
            .store(sample_rate.max(1), Ordering::Release);
        Ok(())
    }

    fn start_unit(&mut self) -> Result<(), ()> {
        {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.start_calls += 1;
            let call = st.start_calls;
            let fails = if st.start_fails_next > 0 {
                st.start_fails_next -= 1;
                true
            } else {
                st.fail_start_calls.remove(&call) || st.start_fails
            };
            st.hal_calls.push(HalCall::Start {
                ok: !fails,
                at: Instant::now(),
            });
            if fails {
                return Err(());
            }
        }
        self.shared.gate.mark_started();
        Ok(())
    }

    fn stop_unit(&mut self) {
        self.shared.gate.started.store(false, Ordering::Release);
        self.shared.gate.stop_barrier(false);
    }

    fn dispose_unit(&mut self) {
        self.shared.gate.stop_barrier(true);
        self.shared.gate.disposed.store(true, Ordering::Release);
    }
}

/// Deterministic fake CoreAudio HAL property source (MT-D5 §5 AU-1c tests 5–6).
///
/// Drives the exact production `HalBackend` listener, latency,
/// `SleepingIsAllowed`, UI-sound, and service-restart state machine.
pub struct FakePropertySource {
    audio_shared: Arc<Shared>,
    hal_shared: Arc<FakeHalShared>,
    core: AudioCore,
    frames: usize,
}

impl FakePropertySource {
    /// Opens an [`Audio`] backed by the production HAL listener router against
    /// `initial_device` (or no device when `None`).
    pub fn open(
        config: AudioConfig,
        initial_device: Option<FakeDeviceSpec>,
        ui_sounds_pref: Option<UiSoundPref>,
    ) -> Result<(Audio, Self), AudioError> {
        Self::open_on(config, initial_device, ui_sounds_pref, None)
    }

    /// [`FakePropertySource::open`] on a scripted monotonic clock
    /// (stamp-domain ns) that the control thread reads for its stall check
    /// and the UI-sound reread: time passes for them only as the test moves
    /// `clock`, so a stopped or starved test process restarts nothing.
    pub fn open_scripted(
        config: AudioConfig,
        initial_device: Option<FakeDeviceSpec>,
        ui_sounds_pref: Option<UiSoundPref>,
        clock: Arc<AtomicU64>,
    ) -> Result<(Audio, Self), AudioError> {
        Self::open_on(config, initial_device, ui_sounds_pref, Some(clock))
    }

    fn open_on(
        config: AudioConfig,
        initial_device: Option<FakeDeviceSpec>,
        ui_sounds_pref: Option<UiSoundPref>,
        scripted_clock: Option<Arc<AtomicU64>>,
    ) -> Result<(Audio, Self), AudioError> {
        let mut devices = BTreeMap::new();
        let default_device = initial_device.map(|d| {
            devices.insert(d.id, d);
            d.id
        });
        let initial_rate = initial_device.map_or(48_000, |d| d.sample_rate.max(1));
        let fake_cfg = FakeOutputConfig {
            sample_rate: initial_rate,
            ..Default::default()
        };
        let mut captured_hal: Option<Arc<FakeHalShared>> = None;
        let audio = Audio::open_with_factory(config, |shared| {
            let hal_shared = Arc::new(FakeHalShared {
                state: Mutex::new(FakeHalState {
                    default_device,
                    devices,
                    ui_sounds_pref,
                    system_listener_regs: 0,
                    device_attaches: BTreeMap::new(),
                    device_detaches: BTreeMap::new(),
                    buffer_requests: BTreeMap::new(),
                    latency_reads: BTreeMap::new(),
                    sleeping_writes: 0,
                    last_sleeping_allowed: None,
                    sleeping_write_fails: false,
                    ui_sound_reads: 0,
                    ui_sound_reread_ns: None,
                    applied_rates: Vec::new(),
                    on_resample: None,
                    start_fails: false,
                    start_fails_next: 0,
                    start_calls: 0,
                    fail_start_calls: BTreeSet::new(),
                    hal_calls: Vec::new(),
                }),
                signals: ListenerSignals::new(Arc::clone(&shared)),
                gate: FakeShared::new(config, &fake_cfg),
                scripted_clock: scripted_clock.clone(),
            });
            captured_hal = Some(Arc::clone(&hal_shared));
            let hal = FakeHal { shared: hal_shared };
            let (state, backend) = HalBackend::new(hal, shared, config.frames);
            (state, Box::new(backend))
        })?;
        let hal_shared = captured_hal.expect("factory always runs");
        let out = Self {
            audio_shared: Arc::clone(&audio.shared),
            hal_shared,
            core: AudioCore::new(initial_rate),
            frames: config.frames as usize,
        };
        Ok((audio, out))
    }

    /// Simulates a `kAudioDeviceProcessorOverload` callback on the IO thread.
    pub fn fire_overload(&self) {
        self.hal_shared.signals.on_overload();
    }

    /// Replaces the current default output device and notifies the default-device listener.
    pub fn switch_default_device(&self, next: Option<FakeDeviceSpec>) {
        {
            let mut st = self
                .hal_shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.default_device = next.map(|d| {
                st.devices.insert(d.id, d);
                d.id
            });
        }
        self.hal_shared
            .signals
            .on_property_flag(FLAG_DEFAULT_DEVICE);
    }

    /// Updates a device's alive flag and notifies the `DeviceIsAlive` listener.
    pub fn set_device_alive(&self, device_id: u32, alive: bool) {
        self.set_device_alive_silent(device_id, alive);
        self.hal_shared.signals.on_property_flag(FLAG_DEVICE_ALIVE);
    }

    /// Updates a device's alive flag without emitting `FLAG_DEVICE_ALIVE`
    /// (for testing recovery delivered exclusively via `ServiceRestarted`).
    pub fn set_device_alive_silent(&self, device_id: u32, alive: bool) {
        let mut st = self
            .hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(dev) = st.devices.get_mut(&device_id) {
            dev.alive = alive;
        }
    }

    /// Updates a device's nominal sample rate and notifies the rate listener.
    pub fn set_device_rate(&self, device_id: u32, sample_rate: u32) {
        {
            let mut st = self
                .hal_shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(dev) = st.devices.get_mut(&device_id) {
                dev.sample_rate = sample_rate;
            }
        }
        self.hal_shared.signals.on_property_flag(FLAG_RATE_CHANGED);
    }

    /// Makes every later `start_unit` fail (`true`) or succeed (`false`).
    pub fn set_start_fails(&self, fails: bool) {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .start_fails = fails;
    }

    /// Makes the next `n` unit starts fail, with no device event (the device
    /// stays present and alive).
    pub fn fail_next_starts(&self, n: u32) {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .start_fails_next = n;
    }

    /// Makes the unit start calls with these numbers (counted from 1 over
    /// the source's life) fail, with no device event.
    pub fn fail_start_calls(&self, calls: &[usize]) {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fail_start_calls
            .extend(calls);
    }

    /// The starts and `SleepingIsAllowed` writes so far, in order, each
    /// start stamped when it was made.
    pub fn hal_calls(&self) -> Vec<HalCall> {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hal_calls
            .clone()
    }

    /// How many unit starts the backend has tried, failed or not.
    pub fn start_calls(&self) -> usize {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .start_calls
    }

    /// Makes every later `SleepingIsAllowed` write fail (`true`: counted, not
    /// landed) or land (`false`).
    pub fn set_sleeping_write_fails(&self, fails: bool) {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sleeping_write_fails = fails;
    }

    /// Sets how long a running output waits between UI-sound reads (the
    /// product's is 2 s).
    pub fn set_ui_sound_reread(&self, every: Duration) {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ui_sound_reread_ns = Some(u64::try_from(every.as_nanos()).unwrap_or(u64::MAX));
    }

    /// How many times the backend has read the UI-sound setting.
    pub fn ui_sound_reads(&self) -> usize {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ui_sound_reads
    }

    /// Notifies `kAudioHardwarePropertyServiceRestarted`.
    pub fn fire_service_restarted(&self) {
        self.hal_shared
            .signals
            .on_property_flag(FLAG_SERVICE_RESTARTED);
    }

    /// Updates the scripted `com.apple.sound.uiaudio.enabled` value.
    pub fn set_ui_sounds_pref(&self, pref: Option<UiSoundPref>) {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ui_sounds_pref = pref;
    }

    /// Drives one stereo IO callback through the production `AudioCore`.
    pub fn drive_callback(
        &mut self,
        entry_ns: u64,
        buf_hw_ns: u64,
        valid: bool,
    ) -> (Vec<f32>, Vec<f32>, RenderResult) {
        let mut left = vec![0.0_f32; self.frames];
        let mut right = vec![0.0_f32; self.frames];
        let Some(_guard) = self.hal_shared.gate.try_enter_callback() else {
            return (
                left,
                right,
                RenderResult {
                    is_silence: true,
                    active_voices: 0,
                    drained: 0,
                },
            );
        };
        let latency = self.hal_shared.gate.out_latency_ns.load(Ordering::Acquire);
        let res = self.core.render(
            &self.audio_shared,
            entry_ns,
            buf_hw_ns,
            valid,
            latency,
            self.frames,
            &mut left,
            &mut right,
        );
        (left, right, res)
    }

    pub fn system_listener_regs(&self) -> usize {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .system_listener_regs
    }

    pub fn device_listener_attaches(&self, device_id: u32) -> usize {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .device_attaches
            .get(&device_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn device_listener_detaches(&self, device_id: u32) -> usize {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .device_detaches
            .get(&device_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn buffer_size_requests(&self, device_id: u32) -> usize {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .buffer_requests
            .get(&device_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn latency_reads(&self, device_id: u32) -> usize {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .latency_reads
            .get(&device_id)
            .copied()
            .unwrap_or(0)
    }

    /// How many `SleepingIsAllowed` writes the backend has made, landed or
    /// not.
    pub fn sleeping_allowed_writes(&self) -> usize {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sleeping_writes
    }

    pub fn applied_rates(&self) -> Vec<u32> {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .applied_rates
            .clone()
    }

    pub fn set_on_resample_hook(&self, hook: Option<Arc<dyn Fn(u32) + Send + Sync>>) {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_resample = hook;
    }

    pub fn last_sleeping_allowed(&self) -> Option<bool> {
        self.hal_shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_sleeping_allowed
    }

    pub fn wait_until_state(&self, target: RunState, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.audio_shared.protocol.load_state() == target {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.audio_shared.protocol.load_state() == target
    }

    pub fn wait_until_sample_rate(&self, target: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self
                .audio_shared
                .banks
                .active_sample_rate
                .load(Ordering::Acquire)
                == target
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.audio_shared
            .banks
            .active_sample_rate
            .load(Ordering::Acquire)
            == target
    }
}

// ---------------------------------------------------------------------------
// macOS real-device diagnostic hooks (MT-D5 §5 AU-1c tests 1–4, 6, 9, 10)
// ---------------------------------------------------------------------------

/// Enables or disables real-device callback timing capture on `audio`
/// (disabled by default so production callbacks never read `Instant::now()`).
#[cfg(target_os = "macos")]
pub fn enable_macos_timing(audio: &Audio, on: bool) {
    audio
        .shared
        .macos_diag
        .record_timing
        .store(on, Ordering::Release);
}

/// Resets real-device callback timing counters on `audio`.
#[cfg(target_os = "macos")]
pub fn reset_macos_timing(audio: &Audio) {
    audio.shared.macos_diag.reset_timing();
}

/// Reads the current real-device macOS callback timing snapshot from `audio`.
#[cfg(target_os = "macos")]
pub fn macos_timing_snapshot(audio: &Audio) -> MacosTimingSnapshot {
    let d = &audio.shared.macos_diag;
    MacosTimingSnapshot {
        callbacks: d.callbacks.load(Ordering::Acquire),
        last_start_bracket_ns: d.last_start_bracket_ns.load(Ordering::Acquire),
        timing_samples: d.timing_samples.load(Ordering::Acquire),
        min_lead_ns: d.min_lead_ns.load(Ordering::Acquire),
        max_lead_ns: d.max_lead_ns.load(Ordering::Acquire),
        max_entry_err_ns: d.max_entry_err_ns.load(Ordering::Acquire),
        first_drain_entry_ns: d.first_drain_entry_ns.load(Ordering::Acquire),
        first_drain_lead_ns: d.first_drain_lead_ns.load(Ordering::Acquire),
    }
}

/// Reads an arbitrary macOS `CFPreferencesCopyAppValue` preference key through
/// `kui-audio`'s exact UI-sound preference reader (for AU-1c test 6 absent-key
/// verification).
#[cfg(target_os = "macos")]
pub fn read_macos_cf_ui_sound_pref(key: &str, app_domain: &str) -> bool {
    crate::platform::macos::read_cf_ui_sound_pref(key, app_domain)
}

/// Runs `cycles` real-device `AudioOutputUnitStop` barrier cycles while a
/// live-voice callback spins for `spin_ns` (MT-D5 §5 AU-1c test 10, gain `0.0`).
#[cfg(target_os = "macos")]
pub fn macos_probe_stop_barrier(
    cycles: usize,
    spin_ns: u64,
    bank: &'static kui_types::sound::SoundBank,
    clip: crate::PcmClip,
) -> Option<StopBarrierReport> {
    crate::platform::macos::probe_stop_barrier(cycles, spin_ns, bank, clip)
}

/// Reads the macOS built-in output device's latency breakdown without changing
/// the system's default output device (MT-D5 §5 AU-1c test 9).
#[cfg(target_os = "macos")]
pub fn macos_builtin_output_latency() -> Option<crate::OutputLatency> {
    crate::platform::macos::read_builtin_output_latency()
}

/// The default output device as a real-device proof records it before it
/// measures (F-766).
#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacosOutput {
    /// The device's `AudioObjectID`.
    pub id: u32,
    /// Its name (`kAudioObjectPropertyName`); empty when it has none.
    pub name: String,
    /// `kAudioDevicePropertyTransportType` as four characters: `bltn` built
    /// in, `usb `, `blue` or `blea` Bluetooth, `airp` AirPlay.
    pub transport: String,
    /// Its latency terms at its nominal rate and buffer size (`unit_ns` 0).
    pub latency: crate::OutputLatency,
}

#[cfg(target_os = "macos")]
impl MacosOutput {
    /// Whether latency and host-time reads on this output count (F-766):
    /// the built-in output, or a wired one whose name `KUI_AUDIO_PINNED_OUTPUT`
    /// gives. Bluetooth adds 150-250 ms of output latency and may switch
    /// devices mid-run (ear detection); AirPlay adds more.
    pub fn counts_for_timing(&self) -> bool {
        self.counts_with_pin(std::env::var("KUI_AUDIO_PINNED_OUTPUT").ok().as_deref())
    }

    /// [`Self::counts_for_timing`] with the pinned name given.
    pub fn counts_with_pin(&self, pinned: Option<&str>) -> bool {
        if self.transport == "bltn" {
            return true;
        }
        let wireless = matches!(self.transport.as_str(), "blue" | "blea" | "airp");
        !wireless && pinned.is_some_and(|name| name == self.name)
    }

    /// One log line: the name, transport, latency terms and whether timing
    /// reads count.
    pub fn line(&self) -> String {
        let l = &self.latency;
        format!(
            "name={:?} transport={:?} id={} sample_rate={} buffer_frames={} device_ns={} stream_ns={} safety_offset_ns={} out_latency_ns={} timing_counts={}",
            self.name,
            self.transport,
            self.id,
            l.sample_rate,
            l.buffer_frames,
            l.device_ns,
            l.stream_ns,
            l.safety_offset_ns,
            l.out_latency_ns,
            self.counts_for_timing()
        )
    }
}

/// Reads the default output device (F-766); `None` with no default output.
#[cfg(target_os = "macos")]
pub fn macos_default_output() -> Option<MacosOutput> {
    let (id, name, transport, latency) = crate::platform::macos::read_default_output()?;
    let transport = transport
        .to_be_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                char::from(b)
            } else {
                '?'
            }
        })
        .collect();
    Some(MacosOutput {
        id,
        name,
        transport,
        latency,
    })
}

/// Watches the default output while a real-device proof runs (F-766).
///
/// A thread of its own reads the default output's id every 50 ms, so a proof
/// that sees the device change reports it rather than failing as a stall or a
/// clock jump. Dropping it stops the thread.
#[cfg(target_os = "macos")]
pub struct MacosOutputWatch {
    first: Option<MacosOutput>,
    /// The default output's id differed from `first`'s at a read.
    changed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
impl MacosOutputWatch {
    /// Reads the default output, prints `AUDIO_PROOF_OUTPUT proof=<proof>`
    /// with [`MacosOutput::line`], and starts watching.
    pub fn start(proof: &str) -> Self {
        let first = macos_default_output();
        match &first {
            Some(output) => println!("AUDIO_PROOF_OUTPUT proof={proof} {}", output.line()),
            None => println!("AUDIO_PROOF_OUTPUT proof={proof} none"),
        }
        let first_id = first.as_ref().map(|output| output.id);
        let changed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped) = (Arc::clone(&changed), Arc::clone(&stop));
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                if crate::platform::macos::read_default_output_id() != first_id {
                    seen.store(true, Ordering::Release);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self {
            first,
            changed,
            stop,
            thread: Some(thread),
        }
    }

    /// The default output at the start.
    pub fn output(&self) -> Option<&MacosOutput> {
        self.first.as_ref()
    }

    /// Whether latency and host-time reads count on the output the proof
    /// started on ([`MacosOutput::counts_for_timing`]).
    pub fn counts_for_timing(&self) -> bool {
        self.first
            .as_ref()
            .is_some_and(MacosOutput::counts_for_timing)
    }

    /// If the default output changed since the start, prints
    /// `AUDIO_PROOF_DEVICE_CHANGED` naming both and returns `true`: the
    /// proof stops there and reports, rather than failing.
    pub fn report_change(&self) -> bool {
        // The thread reads every 50 ms: read once more for a change since.
        let first_id = self.first.as_ref().map(|output| output.id);
        if !self.changed.load(Ordering::Acquire)
            && crate::platform::macos::read_default_output_id() == first_id
        {
            return false;
        }
        let from = self
            .first
            .as_ref()
            .map_or_else(|| "none".to_owned(), MacosOutput::line);
        let to = macos_default_output().map_or_else(|| "none".to_owned(), |output| output.line());
        println!("AUDIO_PROOF_DEVICE_CHANGED from=[{from}] to=[{to}]: not a result");
        true
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacosOutputWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

//! Deterministic headless test harness (`FakeOutput`) and mixer comparison
//! hooks (MT-D5 §2.1, §2.5, §5).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::core::{AudioCore, RenderResult};
use crate::state::{ControlStep, DeviceReturnOutcome, RunState, StopOutcome};
use crate::{Audio, AudioBackend, AudioConfig, AudioError, DeviceEvent, Shared};

#[cfg(target_arch = "aarch64")]
pub use crate::mixer::{clamp_neon, mix_add_neon, mix_add_ramp_neon};
pub use crate::mixer::{clamp_scalar, mix_add_ramp_scalar, mix_add_scalar};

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
}

impl Default for FakeOutputConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            out_latency_ns: 0,
            initial_no_output: false,
            on_start: None,
        }
    }
}

/// Bit 31: `stop()` is in progress (blocks new callbacks until active == 0).
const GATE_STOPPING: u32 = 1 << 31;
/// Bit 30: `Audio` is dropping / disposed (permanently blocks new callbacks).
const GATE_DISPOSED: u32 = 1 << 30;
/// Low 30 bits: number of in-flight `drive_callback_into` calls.
const GATE_ACTIVE_MASK: u32 = !(GATE_STOPPING | GATE_DISPOSED);

struct FakeShared {
    started: AtomicBool,
    disposed: AtomicBool,
    callback_gate: AtomicU32,
    sample_rate: AtomicU32,
    out_latency_ns: AtomicU64,
    buffer_frames: AtomicU32,
    pending_event: Mutex<Option<DeviceEvent>>,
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
            callback_gate: AtomicU32::new(0),
            sample_rate: AtomicU32::new(fake_cfg.sample_rate.max(1)),
            out_latency_ns: AtomicU64::new(fake_cfg.out_latency_ns),
            buffer_frames: AtomicU32::new(config.frames.max(1)),
            pending_event: Mutex::new(None),
        }
    }

    /// Enters an IO callback without allocating; returns `None` while stopped
    /// for a barrier or once permanently disposed.
    #[inline]
    fn try_enter_callback(&self) -> Option<CallbackGuard<'_>> {
        let mut cur = self.callback_gate.load(Ordering::Acquire);
        loop {
            if (cur & (GATE_STOPPING | GATE_DISPOSED)) != 0 {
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

    /// Mirrors `AudioOutputUnitStop`'s barrier: prevents new callbacks from
    /// entering and waits for any in-flight callback to finish before the
    /// control/drop thread touches `Ring::pop`.
    fn stop_barrier(&self, permanent: bool) {
        let flag = if permanent {
            GATE_DISPOSED
        } else {
            GATE_STOPPING
        };
        self.callback_gate.fetch_or(flag, Ordering::AcqRel);
        while (self.callback_gate.load(Ordering::Acquire) & GATE_ACTIVE_MASK) != 0 {
            std::hint::spin_loop();
            std::thread::yield_now();
        }
        if !permanent {
            self.callback_gate
                .fetch_and(!GATE_STOPPING, Ordering::Release);
        }
    }
}

struct FakeBackend {
    fake: Arc<FakeShared>,
    on_start: Option<Box<dyn Fn() + Send>>,
}

impl AudioBackend for FakeBackend {
    fn start(&mut self) -> Result<(), ()> {
        if let Some(hook) = &self.on_start {
            hook();
        }
        self.fake.started.store(true, Ordering::Release);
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

    fn buffer_period(&self) -> Duration {
        let frames = u64::from(self.fake.buffer_frames.load(Ordering::Relaxed).max(1));
        let rate = u64::from(self.fake.sample_rate.load(Ordering::Relaxed).max(1));
        let ns = (u128::from(frames) * 1_000_000_000 / u128::from(rate)) as u64;
        Duration::from_nanos(ns.max(1))
    }

    fn take_device_event(&mut self) -> Option<DeviceEvent> {
        self.fake
            .pending_event
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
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

    /// Updates the scripted sample rate in Hz.
    pub fn set_sample_rate(&mut self, rate: u32) {
        let rate = rate.max(1);
        self.fake.sample_rate.store(rate, Ordering::Relaxed);
        self.core.set_sample_rate(rate);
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
        *self
            .fake
            .pending_event
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ev);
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
        let step = self.shared.protocol.control_start(&mut started, || {
            fake.started.store(true, Ordering::Release);
            Ok(())
        });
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
        let out = self
            .shared
            .protocol
            .control_poll_stopping(at_deadline, &mut started, || {
                fake.started.store(false, Ordering::Release);
                fake.stop_barrier(false);
            });
        matches!(out, StopOutcome::Stopped | StopOutcome::RestartWanted)
    }

    /// Manual control step: simulate device lost -> `NoOutput`.
    pub fn manual_device_lost(&self) {
        let mut started = self.is_started();
        let fake = &self.fake;
        let _ = self.shared.protocol.control_device_lost(&mut started, || {
            fake.started.store(false, Ordering::Release);
            fake.stop_barrier(false);
        });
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

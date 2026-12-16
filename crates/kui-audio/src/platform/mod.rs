//! Platform audio output backends and shared HAL listener router
//! (MT-D5 §2.4, §2.5, §2.9, §2.10, §2.15).

#[cfg(target_os = "macos")]
pub(crate) mod macos;
pub(crate) mod stub;

use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(any(test, feature = "testing"))]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::state::{OutputLatency, Protocol, RunState};
use crate::{AudioBackend, AudioConfig, DeviceEvent, Shared};

/// Hardware listener flag bits set lock-free by CoreAudio property listeners
/// (or a fake property source) and drained exclusively on the control thread.
pub(crate) const FLAG_DEFAULT_DEVICE: u32 = 1 << 0;
pub(crate) const FLAG_RATE_CHANGED: u32 = 1 << 1;
pub(crate) const FLAG_DEVICE_ALIVE: u32 = 1 << 2;
pub(crate) const FLAG_SERVICE_RESTARTED: u32 = 1 << 3;

/// Parsed raw value of the macOS `com.apple.sound.uiaudio.enabled` preference
/// (MT-D5 §2.9, §5 AU-1c test 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiSoundPref {
    /// CoreFoundation `CFBoolean` value.
    Bool(bool),
    /// CoreFoundation `CFNumber` integer value (`0` = off, non-zero = on).
    Int(i64),
    /// Any other CoreFoundation type (unreadable/unexpected).
    Other,
}

/// Interprets a raw `com.apple.sound.uiaudio.enabled` preference value.
///
/// Absent (`None`) or unreadable/wrong-type values read as `true` (enabled),
/// matching macOS where the key is absent on default installations
/// (MT-D5 §2.9, §5 AU-1c test 6).
#[inline]
pub const fn interpret_ui_sound_pref(raw: Option<UiSoundPref>) -> bool {
    match raw {
        Some(UiSoundPref::Bool(b)) => b,
        Some(UiSoundPref::Int(n)) => n != 0,
        None | Some(UiSoundPref::Other) => true,
    }
}

/// How often a running output re-reads the UI-sound setting (MT-D5 §2.9,
/// F-765): at a start, then at the first running wake this long after the
/// last read. The setting is a checkbox the user changes by hand, and the
/// read is a CoreFoundation preferences lookup, the dearest step of a wake;
/// the control thread wakes about twice a second while running (the 500 ms
/// stall check), so this cuts the reads to one every 2 s.
pub(crate) const UI_SOUND_REREAD_NS: u64 = 2_000_000_000;

/// Lock-free signal block shared with hardware property listeners (and
/// `FakePropertySource`). Only the fakes build one today.
#[cfg(any(test, feature = "testing"))]
pub(crate) struct ListenerSignals {
    flags: AtomicU32,
    shared: Arc<Shared>,
}

#[cfg(any(test, feature = "testing"))]
impl ListenerSignals {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self {
            flags: AtomicU32::new(0),
            shared,
        }
    }

    /// Delivered on the IO callback thread (`kAudioDeviceProcessorOverload`):
    /// increments `stats.overloads` and NEVER wakes the control thread
    /// (MT-D5 §2.9, §5 AU-1c test 5).
    #[inline]
    pub(crate) fn on_overload(&self) {
        self.shared
            .protocol
            .stats
            .overloads
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Delivered by control-plane listeners (default device, nominal rate,
    /// device-is-alive, service restarted): sets atomic flag bit and unparks
    /// the control thread.
    #[inline]
    pub(crate) fn on_property_flag(&self, bit: u32) {
        self.flags.fetch_or(bit, Ordering::AcqRel);
        self.shared.protocol.unpark_control();
    }

    #[inline]
    pub(crate) fn take_flags(&self) -> u32 {
        self.flags.swap(0, Ordering::AcqRel)
    }
}

/// Abstraction over CoreAudio HAL / AUHAL operations so the exact same
/// control-thread device, listener, latency, `SleepingIsAllowed`, and UI-sound
/// state machine runs against both real macOS CoreAudio and AU-1c test 5's
/// deterministic fake property source.
pub(crate) trait HalClient: Send {
    fn take_listener_flags(&mut self) -> u32;
    fn sync_overloads(&mut self) {}
    fn set_control_thread(&mut self, _thread: std::thread::Thread) {}
    fn set_initial_core_rate(&mut self, _sample_rate: u32) {}
    fn on_resample_hook(&self) -> Option<Arc<dyn Fn(u32) + Send + Sync>> {
        None
    }
    fn default_output_device(&self) -> Option<u32>;
    fn device_is_alive(&self, device: u32) -> bool;
    fn nominal_sample_rate(&self, device: u32) -> Option<u32>;
    fn request_buffer_frames(&mut self, device: u32, wanted: u32) -> u32;
    fn read_latency(&self, device: u32, sample_rate: u32, buffer_frames: u32) -> OutputLatency;
    fn register_system_listeners(&mut self);
    fn attach_device_listeners(&mut self, device: u32);
    fn detach_device_listeners(&mut self, device: u32);
    /// Writes `kAudioHardwarePropertySleepingIsAllowed`; `true` when the
    /// write landed (an `OSStatus` of 0).
    fn set_sleeping_is_allowed(&mut self, allowed: bool) -> bool;
    fn read_ui_sounds(&self) -> bool;
    /// [`UI_SOUND_REREAD_NS`]; a test's fake shortens it.
    fn ui_sound_reread_ns(&self) -> u64 {
        UI_SOUND_REREAD_NS
    }
    fn apply_stream_format(&mut self, sample_rate: u32) -> Result<(), ()>;
    fn start_unit(&mut self) -> Result<(), ()>;
    fn stop_unit(&mut self);
    fn dispose_unit(&mut self);
    fn now_ns(&self) -> u64 {
        kui_frame::timings::stamp_ns(std::time::Instant::now())
    }
}

/// Control-thread backend driving any [`HalClient`] (real macOS AUHAL or fake
/// property source).
pub(crate) struct HalBackend<H: HalClient> {
    hal: H,
    shared: Arc<Shared>,
    requested_frames: u32,
    current_device: Option<u32>,
    /// Observed hardware device nominal sample rate (used for rate-change
    /// detection, latency conversion, and `buffer_period`). Client stream
    /// format rate always tracks `shared.banks.active_sample_rate` until bank
    /// resampling commits (MT-D5 §2.9).
    device_rate: u32,
    current_buffer_frames: u32,
    format_applied: bool,
    device_lost: bool,
    pending_events: VecDeque<DeviceEvent>,
    /// The `SleepingIsAllowed` value this backend wrote last; `None` before
    /// the first write, after a write that failed, and after a service
    /// restart (the daemon's copy is gone), so the next running wake writes
    /// it again.
    sleeping_allowed: Option<bool>,
    /// `now_ns` at the last UI-sound read ([`UI_SOUND_REREAD_NS`]).
    ui_sounds_read_ns: u64,
}

impl<H: HalClient> HalBackend<H> {
    pub(crate) fn new(mut hal: H, shared: Arc<Shared>, requested_frames: u32) -> (RunState, Self) {
        let requested_frames = requested_frames.max(1);
        hal.register_system_listeners();

        let mut current_device = hal.default_output_device();
        if let Some(dev) = current_device
            && !hal.device_is_alive(dev)
        {
            current_device = None;
        }

        let (initial_state, rate, buf_frames, format_applied, device_lost) =
            if let Some(dev) = current_device {
                hal.attach_device_listeners(dev);
                let buf_frames = hal.request_buffer_frames(dev, requested_frames).max(1);
                let rate = hal.nominal_sample_rate(dev).unwrap_or(48_000).max(1);
                hal.set_initial_core_rate(rate);
                let format_ok = hal.apply_stream_format(rate).is_ok();
                let latency = hal.read_latency(dev, rate, buf_frames);
                shared.set_output_latency(latency);
                if format_ok {
                    (RunState::Stopped, rate, buf_frames, true, false)
                } else {
                    (RunState::NoOutput, rate, buf_frames, false, true)
                }
            } else {
                hal.set_initial_core_rate(48_000);
                let latency = OutputLatency {
                    buffer_frames: requested_frames,
                    sample_rate: 48_000,
                    ..OutputLatency::default()
                };
                shared.set_output_latency(latency);
                (RunState::NoOutput, 48_000, requested_frames, false, true)
            };

        let ui_sounds = hal.read_ui_sounds();
        shared
            .protocol
            .ui_sound_enabled
            .store(ui_sounds, Ordering::Relaxed);

        (
            initial_state,
            Self {
                hal,
                shared,
                requested_frames,
                current_device,
                device_rate: rate,
                current_buffer_frames: buf_frames,
                format_applied,
                device_lost,
                pending_events: VecDeque::new(),
                sleeping_allowed: None,
                ui_sounds_read_ns: 0,
            },
        )
    }

    #[inline]
    fn client_format_rate(&self) -> u32 {
        self.shared
            .banks
            .active_sample_rate
            .load(Ordering::Acquire)
            .max(1)
    }

    /// Re-evaluates the default output device, re-attaches listeners, requests
    /// buffer size, reads latency, and emits device/rate transitions.
    ///
    /// Returns `true` if a `DeviceEvent::Lost` or `DeviceEvent::Returned` state
    /// transition was emitted.
    fn rebind_device(&mut self, re_register_system: bool) -> bool {
        if re_register_system {
            self.hal.register_system_listeners();
            self.format_applied = false;
            self.sleeping_allowed = None;
        }
        if let Some(old_dev) = self.current_device.take() {
            self.hal.detach_device_listeners(old_dev);
        }

        let mut next_dev = self.hal.default_output_device();
        if let Some(dev) = next_dev
            && !self.hal.device_is_alive(dev)
        {
            next_dev = None;
        }

        let client_rate = self.client_format_rate();
        let prev_device_rate = self.device_rate;
        let mut state_transition = false;

        if let Some(dev) = next_dev {
            self.current_device = Some(dev);
            self.hal.attach_device_listeners(dev);
            self.current_buffer_frames = self
                .hal
                .request_buffer_frames(dev, self.requested_frames)
                .max(1);
            let next_device_rate = self
                .hal
                .nominal_sample_rate(dev)
                .unwrap_or(self.device_rate)
                .max(1);
            self.device_rate = next_device_rate;
            let latency = self
                .hal
                .read_latency(dev, next_device_rate, self.current_buffer_frames);
            self.shared.set_output_latency(latency);

            if self.device_lost {
                self.format_applied = false;
                // Always apply the active bank/client rate before leaving
                // `NoOutput` so AUHAL converts in the gap while the resampler
                // produces banks at `next_device_rate` (MT-D5 §2.9).
                if self.hal.apply_stream_format(client_rate).is_ok() {
                    self.format_applied = true;
                    self.device_lost = false;
                    self.pending_events.push_back(DeviceEvent::Returned);
                    state_transition = true;
                } else {
                    self.pending_events.push_back(DeviceEvent::DeviceActivity);
                }
            } else {
                self.pending_events.push_back(DeviceEvent::DeviceActivity);
            }
            if next_device_rate != client_rate || next_device_rate != prev_device_rate {
                self.pending_events
                    .push_back(DeviceEvent::RateChanged(next_device_rate));
            }
        } else {
            self.current_device = None;
            self.format_applied = false;
            if !self.device_lost {
                self.device_lost = true;
                self.pending_events.push_back(DeviceEvent::Lost);
                state_transition = true;
            } else {
                self.pending_events.push_back(DeviceEvent::DeviceActivity);
            }
        }
        state_transition
    }

    /// Writes `SleepingIsAllowed` = `allowed` and notes it if it landed: a
    /// write the HAL refused at a running wake or a start is tried again at
    /// the next running wake; one refused at a stop or at the drop stays
    /// until the next start.
    fn write_sleeping_allowed(&mut self, allowed: bool) {
        let landed = self.hal.set_sleeping_is_allowed(allowed);
        self.sleeping_allowed = landed.then_some(allowed);
    }

    /// Reads the UI-sound setting into the protocol and notes when.
    fn read_ui_sounds(&mut self) {
        let ui_on = self.hal.read_ui_sounds();
        self.shared
            .protocol
            .ui_sound_enabled
            .store(ui_on, Ordering::Relaxed);
        self.ui_sounds_read_ns = self.hal.now_ns();
    }

    fn drain_hardware_flags(&mut self) {
        self.hal.sync_overloads();
        let flags = self.hal.take_listener_flags();
        if flags == 0 {
            return;
        }

        if (flags & FLAG_SERVICE_RESTARTED) != 0 {
            let state_transition = self.rebind_device(true);
            if !state_transition {
                self.pending_events.push_back(DeviceEvent::ServiceRestarted);
            }
            return;
        }

        if (flags & FLAG_DEFAULT_DEVICE) != 0 {
            let _ = self.rebind_device(false);
        }

        if (flags & FLAG_DEVICE_ALIVE) != 0 {
            let alive = self
                .current_device
                .is_some_and(|dev| self.hal.device_is_alive(dev));
            if !alive {
                self.format_applied = false;
                if !self.device_lost {
                    self.device_lost = true;
                    self.pending_events.push_back(DeviceEvent::Lost);
                }
            } else if self.device_lost {
                // Re-request buffer size, re-read rate & latency, apply client
                // format, and emit `Returned` (+ `RateChanged` if needed).
                let _ = self.rebind_device(false);
            } else {
                self.pending_events.push_back(DeviceEvent::DeviceActivity);
            }
        }

        if (flags & FLAG_RATE_CHANGED) != 0
            && let Some(dev) = self.current_device
        {
            if let Some(rate) = self.hal.nominal_sample_rate(dev) {
                let rate = rate.max(1);
                let client_rate = self.client_format_rate();
                let prev_device_rate = self.device_rate;
                self.device_rate = rate;
                let latency = self.hal.read_latency(dev, rate, self.current_buffer_frames);
                self.shared.set_output_latency(latency);
                if rate != client_rate || rate != prev_device_rate {
                    self.pending_events
                        .push_back(DeviceEvent::RateChanged(rate));
                } else {
                    self.pending_events.push_back(DeviceEvent::DeviceActivity);
                }
            } else {
                self.pending_events.push_back(DeviceEvent::DeviceActivity);
            }
        }
    }
}

impl<H: HalClient> AudioBackend for HalBackend<H> {
    fn initial_sample_rate(&self) -> u32 {
        self.device_rate.max(1)
    }

    fn on_control_thread_start(&mut self, thread: std::thread::Thread) {
        self.hal.set_control_thread(thread);
    }

    fn on_resample_hook(&self) -> Option<Arc<dyn Fn(u32) + Send + Sync>> {
        self.hal.on_resample_hook()
    }

    fn start(&mut self) -> Result<(), ()> {
        let client_rate = self.client_format_rate();
        if !self.format_applied {
            if self.hal.apply_stream_format(client_rate).is_err() {
                self.device_lost = true;
                return Err(());
            }
            self.format_applied = true;
        }
        if let Some(dev) = self.current_device {
            let latency = self
                .hal
                .read_latency(dev, self.device_rate, self.current_buffer_frames);
            self.shared.set_output_latency(latency);
        }
        if self.hal.start_unit().is_err() {
            self.device_lost = true;
            self.format_applied = false;
            return Err(());
        }
        // MT-D5 §2.10: `kAudioHardwarePropertySleepingIsAllowed` is 0 while
        // `always_live` (holds off idle sleep for an audible hidden alarm) and
        // 1 otherwise, written at each start (never relying on the default),
        // and only once the unit runs: a failed start leaves it as it was.
        // `stop` writes 1 again once the IO has stopped.
        self.write_sleeping_allowed(!self.shared.protocol.is_always_live());
        // MT-D5 §2.9: read UI-sound setting after `AudioOutputUnitStart` returns.
        self.read_ui_sounds();
        Ok(())
    }

    fn stop(&mut self) {
        self.hal.stop_unit();
        self.hal.sync_overloads();
        // The property is process-wide: once this unit's IO has stopped (idle,
        // a lost device, a restart or the drop), hand back 1 so other audio in
        // the process is not held awake. The next start writes it again.
        self.write_sleeping_allowed(true);
    }

    fn dispose(&mut self) {
        // Let `dispose_unit` stop, uninitialize, and dispose AUHAL BEFORE
        // detaching hardware listeners so no live render callback races
        // teardown.
        self.current_device = None;
        self.hal.dispose_unit();
    }

    fn set_format_rate(&mut self, sample_rate: u32) {
        let rate = sample_rate.max(1);
        self.format_applied = self.hal.apply_stream_format(rate).is_ok();
        if let Some(dev) = self.current_device {
            let latency = self
                .hal
                .read_latency(dev, self.device_rate, self.current_buffer_frames);
            self.shared.set_output_latency(latency);
        }
    }

    fn on_running_wake(&mut self, proto: &Protocol) {
        // MT-D5 §2.9–§2.10: on each control wake while running, bring
        // `SleepingIsAllowed` up to date (`0` while `always_live`, `1`
        // otherwise), written only when it differs from this backend's last
        // write that landed (none after a failed write or a service restart),
        // and re-read the UI-sound setting once `UI_SOUND_REREAD_NS` has
        // passed since the last read.
        self.hal.sync_overloads();
        let sleeping_allowed = !proto.is_always_live();
        if self.sleeping_allowed != Some(sleeping_allowed) {
            self.write_sleeping_allowed(sleeping_allowed);
        }
        let since_read = self.hal.now_ns().saturating_sub(self.ui_sounds_read_ns);
        if since_read >= self.hal.ui_sound_reread_ns() {
            self.read_ui_sounds();
        }
    }

    fn now_ns(&self) -> u64 {
        self.hal.now_ns()
    }

    fn start_retry_ready(&mut self) -> bool {
        // A failed start sets `device_lost` and keeps `current_device`. A
        // device that is gone either cleared it (`rebind_device` found none)
        // or reads not alive (a `DeviceIsAlive` loss keeps the id).
        self.device_lost
            && self
                .current_device
                .is_some_and(|dev| self.hal.device_is_alive(dev))
    }

    fn retry_start(&mut self) {
        let _ = self.rebind_device(false);
    }

    fn buffer_period(&self) -> Duration {
        let rate = u128::from(self.device_rate.max(1));
        let frames = u128::from(self.current_buffer_frames.max(1));
        let ns = (frames * 1_000_000_000 / rate).max(1_000_000);
        Duration::from_nanos(ns as u64)
    }

    fn take_device_event(&mut self) -> Option<DeviceEvent> {
        self.drain_hardware_flags();
        self.pending_events.pop_front()
    }
}

/// Opens the default platform audio backend for [`crate::Audio::open`].
#[cfg(any(not(target_os = "macos"), feature = "force-stub"))]
pub(crate) fn open_default_backend(
    _shared: Arc<Shared>,
    _config: AudioConfig,
) -> (RunState, Box<dyn AudioBackend>) {
    (RunState::NoOutput, Box::new(stub::StubBackend))
}

/// Opens the macOS AUHAL `DefaultOutput` backend for [`crate::Audio::open`].
#[cfg(all(target_os = "macos", not(feature = "force-stub")))]
pub(crate) fn open_default_backend(
    shared: Arc<Shared>,
    config: AudioConfig,
) -> (RunState, Box<dyn AudioBackend>) {
    macos::open_macos_backend(shared, config)
}

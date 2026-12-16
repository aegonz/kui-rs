//! macOS CoreAudio AUHAL `DefaultOutput` backend (MT-D5 §2.5, §2.9, §2.10).
//!
//! - Zero third-party CoreAudio crates: links `AudioToolbox`, `CoreAudio` and
//!   `CoreFoundation` via minimal `extern "C"` bindings.
//! - The render callback runs directly on CoreAudio's IO thread (no KUI
//!   realtime thread, no workgroup join, no locks, no allocations, no syscalls).
//! - Hardware property listeners only touch atomics (overload never unparks
//!   the control thread); all HAL queries and listener re-registrations run on
//!   the control thread.

#![allow(unsafe_code)]

use core::ffi::c_void;
use core::ptr;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::Thread;

use kui_frame::timings::timing_epoch;
use kui_frame::vsync::macos::host_time::{HostClock, mach_timebase};

use crate::Shared;
use crate::core::AudioCore;
use crate::platform::{
    FLAG_DEFAULT_DEVICE, FLAG_DEVICE_ALIVE, FLAG_RATE_CHANGED, FLAG_SERVICE_RESTARTED, HalClient,
    UiSoundPref, interpret_ui_sound_pref,
};
use crate::state::{OutputLatency, RunState};
use crate::wav::MAX_SAMPLE_RATE;

// ---------------------------------------------------------------------------
// Minimal CoreAudio / AudioToolbox / CoreFoundation FFI bindings
// ---------------------------------------------------------------------------

type OSStatus = i32;
type AudioObjectID = u32;
type AudioUnit = *mut c_void;
type AudioComponent = *mut c_void;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFTypeID = usize;

const fn fourcc(bytes: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*bytes)
}

// AudioToolbox constants (AUComponent.h / AudioUnitProperties.h)
const K_AUDIO_UNIT_TYPE_OUTPUT: u32 = fourcc(b"auou");
const K_AUDIO_UNIT_SUBTYPE_DEFAULT_OUTPUT: u32 = fourcc(b"def ");
const K_AUDIO_UNIT_MANUFACTURER_APPLE: u32 = fourcc(b"appl");
const K_AUDIO_UNIT_SCOPE_GLOBAL: u32 = 0;
const K_AUDIO_UNIT_SCOPE_INPUT: u32 = 1;
const K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT: u32 = 8;
const K_AUDIO_UNIT_PROPERTY_LATENCY: u32 = 12;
const K_AUDIO_UNIT_PROPERTY_MAX_FRAMES_PER_SLICE: u32 = 14;
const K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK: u32 = 23;
const K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE: u32 = 1 << 4;

// CoreAudioTypes constants (CoreAudioBaseTypes.h)
const K_AUDIO_FORMAT_LINEAR_PCM: u32 = fourcc(b"lpcm");
const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
const K_AUDIO_FORMAT_FLAG_IS_NON_INTERLEAVED: u32 = 1 << 5;
const K_AUDIO_TIME_STAMP_HOST_TIME_VALID: u32 = 1 << 1;

// CoreAudio HAL constants (AudioHardware.h / AudioHardwareBase.h)
const K_AUDIO_OBJECT_UNKNOWN: AudioObjectID = 0;
const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 1;
const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = fourcc(b"glob");
const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: u32 = fourcc(b"outp");
const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
#[cfg(any(test, feature = "testing"))]
const K_AUDIO_HARDWARE_PROPERTY_DEVICES: u32 = fourcc(b"dev#");
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = fourcc(b"dOut");
const K_AUDIO_HARDWARE_PROPERTY_SLEEPING_IS_ALLOWED: u32 = fourcc(b"slep");
const K_AUDIO_HARDWARE_PROPERTY_SERVICE_RESTARTED: u32 = fourcc(b"srst");
#[cfg(any(test, feature = "testing"))]
const K_AUDIO_DEVICE_PROPERTY_TRANSPORT_TYPE: u32 = fourcc(b"tran");
#[cfg(any(test, feature = "testing"))]
const K_AUDIO_DEVICE_TRANSPORT_TYPE_BUILT_IN: u32 = fourcc(b"bltn");
#[cfg(any(test, feature = "testing"))]
const K_AUDIO_OBJECT_PROPERTY_NAME: u32 = fourcc(b"lnam");
const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: u32 = fourcc(b"nsrt");
const K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE: u32 = fourcc(b"livn");
const K_AUDIO_DEVICE_PROCESSOR_OVERLOAD: u32 = fourcc(b"over");
const K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE: u32 = fourcc(b"fsiz");
const K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE_RANGE: u32 = fourcc(b"fsz#");
const K_AUDIO_DEVICE_PROPERTY_LATENCY: u32 = fourcc(b"ltnc");
const K_AUDIO_DEVICE_PROPERTY_SAFETY_OFFSET: u32 = fourcc(b"saft");
const K_AUDIO_DEVICE_PROPERTY_STREAMS: u32 = fourcc(b"stm#");
const K_AUDIO_STREAM_PROPERTY_LATENCY: u32 = K_AUDIO_DEVICE_PROPERTY_LATENCY;

// CoreFoundation constants (CFString.h / CFNumber.h)
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT64_TYPE: isize = 4;

const MAX_FRAMES_PER_SLICE: u32 = 4_096;

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioComponentDescription {
    component_type: u32,
    component_sub_type: u32,
    component_manufacturer: u32,
    component_flags: u32,
    component_flags_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioStreamBasicDescription {
    m_sample_rate: f64,
    m_format_id: u32,
    m_format_flags: u32,
    m_bytes_per_packet: u32,
    m_frames_per_packet: u32,
    m_bytes_per_frame: u32,
    m_channels_per_frame: u32,
    m_bits_per_channel: u32,
    m_reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SmpteTime {
    m_subframes: i16,
    m_subframe_divisor: i16,
    m_counter: u32,
    m_type: u32,
    m_flags: u32,
    m_hours: i16,
    m_minutes: i16,
    m_seconds: i16,
    m_frames: i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioTimeStamp {
    m_sample_time: f64,
    m_host_time: u64,
    m_rate_scalar: f64,
    m_word_clock_time: u64,
    m_smpte_time: SmpteTime,
    m_flags: u32,
    m_reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioBuffer {
    m_number_channels: u32,
    m_data_byte_size: u32,
    m_data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    m_number_buffers: u32,
    m_buffers: [AudioBuffer; 1],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioValueRange {
    m_minimum: f64,
    m_maximum: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioObjectPropertyAddress {
    m_selector: u32,
    m_scope: u32,
    m_element: u32,
}

type AURenderCallback = unsafe extern "C" fn(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    in_time_stamp: *const AudioTimeStamp,
    in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut AudioBufferList,
) -> OSStatus;

#[repr(C)]
struct AURenderCallbackStruct {
    input_proc: Option<AURenderCallback>,
    input_proc_ref_con: *mut c_void,
}

type AudioObjectPropertyListenerProc = unsafe extern "C" fn(
    in_object_id: AudioObjectID,
    in_number_addresses: u32,
    in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> OSStatus;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioComponentFindNext(
        in_component: AudioComponent,
        in_desc: *const AudioComponentDescription,
    ) -> AudioComponent;
    fn AudioComponentInstanceNew(
        in_component: AudioComponent,
        out_instance: *mut AudioUnit,
    ) -> OSStatus;
    fn AudioComponentInstanceDispose(in_instance: AudioUnit) -> OSStatus;
    fn AudioUnitInitialize(in_unit: AudioUnit) -> OSStatus;
    fn AudioUnitUninitialize(in_unit: AudioUnit) -> OSStatus;
    fn AudioUnitSetProperty(
        in_unit: AudioUnit,
        in_id: u32,
        in_scope: u32,
        in_element: u32,
        in_data: *const c_void,
        in_data_size: u32,
    ) -> OSStatus;
    fn AudioUnitGetProperty(
        in_unit: AudioUnit,
        in_id: u32,
        in_scope: u32,
        in_element: u32,
        out_data: *mut c_void,
        io_data_size: *mut u32,
    ) -> OSStatus;
    fn AudioOutputUnitStart(ci: AudioUnit) -> OSStatus;
    fn AudioOutputUnitStop(ci: AudioUnit) -> OSStatus;
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_qualifier_data_size: u32,
        in_qualifier_data: *const c_void,
        out_data_size: *mut u32,
    ) -> OSStatus;
    fn AudioObjectGetPropertyData(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_qualifier_data_size: u32,
        in_qualifier_data: *const c_void,
        io_data_size: *mut u32,
        out_data: *mut c_void,
    ) -> OSStatus;
    fn AudioObjectSetPropertyData(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_qualifier_data_size: u32,
        in_qualifier_data: *const c_void,
        in_data_size: u32,
        in_data: *const c_void,
    ) -> OSStatus;
    fn AudioObjectAddPropertyListener(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_listener: AudioObjectPropertyListenerProc,
        in_client_data: *mut c_void,
    ) -> OSStatus;
    fn AudioObjectRemovePropertyListener(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_listener: AudioObjectPropertyListenerProc,
        in_client_data: *mut c_void,
    ) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFBooleanGetTypeID() -> CFTypeID;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFNumberGetValue(number: CFTypeRef, the_type: isize, value_ptr: *mut c_void) -> u8;
    fn CFRelease(cf: CFTypeRef);
    #[cfg(any(test, feature = "testing"))]
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut core::ffi::c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
}

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
}

// ---------------------------------------------------------------------------
// CoreFoundation UI-sound preference reader (MT-D5 §2.9, §5 AU-1c test 6)
// ---------------------------------------------------------------------------

/// Reads a preference key from the given macOS application domain via
/// `CFPreferencesCopyAppValue` and interprets it with
/// [`interpret_ui_sound_pref`].
///
/// Never passes `kCFPreferencesAnyApplication`. Absent, unreadable, or
/// wrong-type values return `true`.
pub(crate) fn read_cf_ui_sound_pref(key: &str, app_domain: &str) -> bool {
    // SAFETY: `key` and `app_domain` are valid UTF-8 slices; created CFString
    // refs and any returned CFPropertyListRef are unconditionally released.
    unsafe {
        let cf_key = CFStringCreateWithBytes(
            ptr::null(),
            key.as_ptr(),
            key.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        );
        if cf_key.is_null() {
            return interpret_ui_sound_pref(None);
        }
        let cf_app = CFStringCreateWithBytes(
            ptr::null(),
            app_domain.as_ptr(),
            app_domain.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        );
        if cf_app.is_null() {
            CFRelease(cf_key);
            return interpret_ui_sound_pref(None);
        }

        let val = CFPreferencesCopyAppValue(cf_key, cf_app);
        CFRelease(cf_app);
        CFRelease(cf_key);

        if val.is_null() {
            return interpret_ui_sound_pref(None);
        }

        let type_id = CFGetTypeID(val);
        let parsed = if type_id == CFBooleanGetTypeID() {
            Some(UiSoundPref::Bool(CFBooleanGetValue(val) != 0))
        } else if type_id == CFNumberGetTypeID() {
            let mut n: i64 = 0;
            if CFNumberGetValue(val, K_CF_NUMBER_SINT64_TYPE, (&raw mut n).cast()) != 0 {
                Some(UiSoundPref::Int(n))
            } else {
                Some(UiSoundPref::Other)
            }
        } else {
            Some(UiSoundPref::Other)
        };
        CFRelease(val);
        interpret_ui_sound_pref(parsed)
    }
}

/// Reads macOS's "Play user interface sound effects" setting
/// (`com.apple.sound.uiaudio.enabled` in `com.apple.systemsound`).
pub(crate) fn read_macos_ui_sounds() -> bool {
    read_cf_ui_sound_pref("com.apple.sound.uiaudio.enabled", "com.apple.systemsound")
}

// ---------------------------------------------------------------------------
// Lock-free real-device callback diagnostics (inert in production)
// ---------------------------------------------------------------------------

/// Lock-free callback diagnostics shared between `Audio` and the macOS IO
/// render callback. All test hooks stay disabled (`false`) in production so
/// normal callbacks do one relaxed load and zero extra clocks or work.
pub(crate) struct MacosDiag {
    pub(crate) callbacks: AtomicU64,
    pub(crate) last_start_bracket_ns: AtomicU64,
    pub(crate) record_timing: AtomicBool,
    pub(crate) timing_samples: AtomicU64,
    pub(crate) min_lead_ns: AtomicI64,
    pub(crate) max_lead_ns: AtomicI64,
    pub(crate) max_entry_err_ns: AtomicU64,
    pub(crate) first_drain_entry_ns: AtomicU64,
    pub(crate) first_drain_lead_ns: AtomicI64,
    pub(crate) spin_ns: AtomicU64,
    pub(crate) in_spin: AtomicBool,
    pub(crate) last_exit_ns: AtomicU64,
}

impl MacosDiag {
    pub(crate) fn new() -> Self {
        Self {
            callbacks: AtomicU64::new(0),
            last_start_bracket_ns: AtomicU64::new(0),
            record_timing: AtomicBool::new(false),
            timing_samples: AtomicU64::new(0),
            min_lead_ns: AtomicI64::new(i64::MAX),
            max_lead_ns: AtomicI64::new(i64::MIN),
            max_entry_err_ns: AtomicU64::new(0),
            first_drain_entry_ns: AtomicU64::new(0),
            first_drain_lead_ns: AtomicI64::new(0),
            spin_ns: AtomicU64::new(0),
            in_spin: AtomicBool::new(false),
            last_exit_ns: AtomicU64::new(0),
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn reset_timing(&self) {
        self.timing_samples.store(0, Ordering::Relaxed);
        self.min_lead_ns.store(i64::MAX, Ordering::Relaxed);
        self.max_lead_ns.store(i64::MIN, Ordering::Relaxed);
        self.max_entry_err_ns.store(0, Ordering::Relaxed);
        self.first_drain_entry_ns.store(0, Ordering::Relaxed);
        self.first_drain_lead_ns.store(0, Ordering::Relaxed);
    }
}

/// Snapshot of real-device macOS callback timing diagnostics for AU-1c tests.
#[cfg(any(test, feature = "testing"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MacosTimingSnapshot {
    pub callbacks: u64,
    pub last_start_bracket_ns: u64,
    pub timing_samples: u64,
    pub min_lead_ns: i64,
    pub max_lead_ns: i64,
    pub max_entry_err_ns: u64,
    pub first_drain_entry_ns: u64,
    pub first_drain_lead_ns: i64,
}

// ---------------------------------------------------------------------------
// Strict IO-thread render callback module (zero indexing, unwrap, expect, alloc)
// ---------------------------------------------------------------------------

mod io_cb {
    #![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

    use core::ffi::c_void;
    use core::slice;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use kui_frame::timings::stamp_ns;
    use kui_frame::vsync::macos::host_time::ticks_to_ns;

    use super::{
        AudioBuffer, AudioBufferList, AudioTimeStamp, K_AUDIO_TIME_STAMP_HOST_TIME_VALID,
        K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE, MacosDiag, OSStatus, mach_absolute_time,
    };
    use crate::Shared;
    use crate::core::AudioCore;

    pub(super) struct RenderCtx {
        pub(super) shared: Arc<Shared>,
        pub(super) core: AudioCore,
        pub(super) timebase_numer: u32,
        pub(super) timebase_denom: u32,
        pub(super) epoch_host_ns: Arc<AtomicU64>,
        pub(super) out_latency_ns: Arc<AtomicU64>,
        pub(super) diag: Arc<MacosDiag>,
        pub(super) listener_slot: &'static super::StaticListenerSlot,
    }

    #[inline]
    fn atomic_min_i64(atom: &std::sync::atomic::AtomicI64, val: i64) {
        let mut cur = atom.load(Ordering::Relaxed);
        while val < cur {
            match atom.compare_exchange_weak(cur, val, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn atomic_max_i64(atom: &std::sync::atomic::AtomicI64, val: i64) {
        let mut cur = atom.load(Ordering::Relaxed);
        while val > cur {
            match atom.compare_exchange_weak(cur, val, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn atomic_max_u64(atom: &AtomicU64, val: u64) {
        let mut cur = atom.load(Ordering::Relaxed);
        while val > cur {
            match atom.compare_exchange_weak(cur, val, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn record_entry_diag(ctx: &RenderCtx, entry_ns: u64, buf_hw_ns: u64, valid: bool) {
        let instant_ns = stamp_ns(std::time::Instant::now());
        atomic_max_u64(&ctx.diag.max_entry_err_ns, instant_ns.abs_diff(entry_ns));
        if valid {
            let lead = (buf_hw_ns as i128 - entry_ns as i128)
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
            atomic_min_i64(&ctx.diag.min_lead_ns, lead);
            atomic_max_i64(&ctx.diag.max_lead_ns, lead);
            ctx.diag.timing_samples.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    fn maybe_spin_for_stop_test(ctx: &RenderCtx, entry_host_ns: u64) {
        let spin_ns = ctx.diag.spin_ns.load(Ordering::Relaxed);
        if spin_ns == 0 {
            return;
        }
        ctx.diag.in_spin.store(true, Ordering::Release);
        let target_host = entry_host_ns.saturating_add(spin_ns);
        while ticks_to_ns(
            unsafe { mach_absolute_time() },
            ctx.timebase_numer,
            ctx.timebase_denom,
        ) < target_host
        {
            core::hint::spin_loop();
        }
        ctx.diag
            .last_exit_ns
            .store(stamp_ns(std::time::Instant::now()), Ordering::Release);
        ctx.diag.in_spin.store(false, Ordering::Release);
    }

    /// CoreAudio AUHAL render callback executed directly on CoreAudio's IO
    /// thread (MT-D5 §2.5, §2.9).
    ///
    /// Performs zero locks, zero heap allocations, zero syscalls/unparks, and
    /// never panics across `extern "C"`.
    pub(super) unsafe extern "C" fn render_callback(
        in_ref_con: *mut c_void,
        io_action_flags: *mut u32,
        in_time_stamp: *const AudioTimeStamp,
        _in_bus_number: u32,
        in_number_frames: u32,
        io_data: *mut AudioBufferList,
    ) -> OSStatus {
        if in_ref_con.is_null() || io_data.is_null() {
            return 0;
        }
        // SAFETY: `in_ref_con` points to a heap-allocated `RenderCtx` owned by
        // `MacosHal` and exclusively accessed by CoreAudio's single IO thread
        // until after `AudioOutputUnitStop` + `AudioComponentInstanceDispose`.
        let ctx = unsafe { &mut *in_ref_con.cast::<RenderCtx>() };

        // Read `mach_absolute_time` once at callback entry and convert via the
        // timebase cached at `open` (never touches `OnceLock` on the IO thread).
        let entry_ticks = unsafe { mach_absolute_time() };
        let entry_host_ns = ticks_to_ns(entry_ticks, ctx.timebase_numer, ctx.timebase_denom);
        let epoch_host_ns = ctx.epoch_host_ns.load(Ordering::Acquire);
        let entry_ns = entry_host_ns.saturating_sub(epoch_host_ns);

        let (valid, buf_hw_ns) = if in_time_stamp.is_null() {
            (false, 0)
        } else {
            // SAFETY: CoreAudio passes a valid `AudioTimeStamp` pointer.
            let ts = unsafe { &*in_time_stamp };
            if (ts.m_flags & K_AUDIO_TIME_STAMP_HOST_TIME_VALID) != 0 {
                let hw_host_ns =
                    ticks_to_ns(ts.m_host_time, ctx.timebase_numer, ctx.timebase_denom);
                (true, hw_host_ns.saturating_sub(epoch_host_ns))
            } else {
                (false, 0)
            }
        };

        let record_timing = ctx.diag.record_timing.load(Ordering::Relaxed);
        if record_timing {
            record_entry_diag(ctx, entry_ns, buf_hw_ns, valid);
        }

        // SAFETY: `io_data` is non-null and holds `m_number_buffers` trailing
        // `AudioBuffer` elements allocated by CoreAudio.
        let num_buffers = unsafe { (*io_data).m_number_buffers as usize };
        let buffers_ptr: *mut AudioBuffer = unsafe { (&raw mut (*io_data).m_buffers).cast() };
        let buffers = unsafe { slice::from_raw_parts_mut(buffers_ptr, num_buffers) };

        let frames = in_number_frames as usize;
        let Some((first_buf, rest)) = buffers.split_first_mut() else {
            if !io_action_flags.is_null() {
                unsafe {
                    *io_action_flags |= K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE;
                }
            }
            ctx.diag.callbacks.fetch_add(1, Ordering::Relaxed);
            return 0;
        };
        let Some(second_buf) = rest.first_mut() else {
            if !first_buf.m_data.is_null() && first_buf.m_data.cast::<f32>().is_aligned() {
                let n = (first_buf.m_data_byte_size as usize) / core::mem::size_of::<f32>();
                // SAFETY: CoreAudio provides a non-null, f32-aligned buffer of `m_data_byte_size` bytes.
                let slice_l =
                    unsafe { slice::from_raw_parts_mut(first_buf.m_data.cast::<f32>(), n) };
                slice_l.fill(0.0);
            }
            if !io_action_flags.is_null() {
                unsafe {
                    *io_action_flags |= K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE;
                }
            }
            ctx.diag.callbacks.fetch_add(1, Ordering::Relaxed);
            return 0;
        };

        if first_buf.m_data.is_null()
            || second_buf.m_data.is_null()
            || first_buf.m_data == second_buf.m_data
            || !first_buf.m_data.cast::<f32>().is_aligned()
            || !second_buf.m_data.cast::<f32>().is_aligned()
        {
            if !io_action_flags.is_null() {
                unsafe {
                    *io_action_flags |= K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE;
                }
            }
            ctx.diag.callbacks.fetch_add(1, Ordering::Relaxed);
            return 0;
        }

        let cap_l = (first_buf.m_data_byte_size as usize) / core::mem::size_of::<f32>();
        let cap_r = (second_buf.m_data_byte_size as usize) / core::mem::size_of::<f32>();
        let safe_frames = frames.min(cap_l).min(cap_r);

        // SAFETY: Both non-interleaved channel buffers are non-null, distinct,
        // and f32-aligned buffers provided by AUHAL with at least `safe_frames`
        // elements.
        let left =
            unsafe { slice::from_raw_parts_mut(first_buf.m_data.cast::<f32>(), safe_frames) };
        let right =
            unsafe { slice::from_raw_parts_mut(second_buf.m_data.cast::<f32>(), safe_frames) };

        let out_latency_ns = ctx.out_latency_ns.load(Ordering::Acquire);
        let res = ctx.core.render(
            &ctx.shared,
            entry_ns,
            buf_hw_ns,
            valid,
            out_latency_ns,
            safe_frames,
            left,
            right,
        );

        let ov = ctx.listener_slot.overloads.swap(0, Ordering::Relaxed);
        if ov > 0 {
            ctx.shared
                .protocol
                .stats
                .overloads
                .fetch_add(ov, Ordering::Relaxed);
        }

        if record_timing
            && res.drained > 0
            && ctx
                .diag
                .first_drain_entry_ns
                .compare_exchange(0, entry_ns.max(1), Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            let lead = (buf_hw_ns as i128 - entry_ns as i128)
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
            ctx.diag.first_drain_lead_ns.store(lead, Ordering::Release);
        }

        if !io_action_flags.is_null() {
            if res.is_silence {
                unsafe {
                    *io_action_flags |= K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE;
                }
            } else {
                unsafe {
                    *io_action_flags &= !K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE;
                }
            }
        }

        maybe_spin_for_stop_test(ctx, entry_host_ns);
        ctx.diag.callbacks.fetch_add(1, Ordering::Relaxed);
        0
    }
}

// ---------------------------------------------------------------------------
// Never-freed `'static` listener-slot pool & CoreAudio HAL property callbacks
// ---------------------------------------------------------------------------

/// Lightweight, never-freed listener context passed as `in_client_data` to
/// `AudioObjectAddPropertyListener`.
///
/// CoreAudio's `AudioObjectRemovePropertyListener` stops *future* deliveries
/// but does not synchronously drain already-queued HAL notification callbacks;
/// backing `in_client_data` with a `'static` reusable slot guarantees zero
/// use-after-free while holding zero `Arc<Shared>` references so `Shared` and
/// decoded banks drop cleanly on `Audio::drop`.
struct StaticListenerSlot {
    active: AtomicBool,
    flags: AtomicU32,
    overloads: AtomicU64,
    control_thread: Mutex<Option<Thread>>,
}

static LISTENER_SLOT_POOL: Mutex<VecDeque<&'static StaticListenerSlot>> =
    Mutex::new(VecDeque::new());

fn acquire_listener_slot() -> &'static StaticListenerSlot {
    let slot = LISTENER_SLOT_POOL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop_front()
        .unwrap_or_else(|| {
            Box::leak(Box::new(StaticListenerSlot {
                active: AtomicBool::new(false),
                flags: AtomicU32::new(0),
                overloads: AtomicU64::new(0),
                control_thread: Mutex::new(None),
            }))
        });
    slot.flags.store(0, Ordering::Release);
    slot.overloads.store(0, Ordering::Release);
    *slot
        .control_thread
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    slot.active.store(true, Ordering::Release);
    slot
}

fn release_listener_slot(slot: &'static StaticListenerSlot) {
    slot.active.store(false, Ordering::Release);
    {
        let mut guard = slot
            .control_thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }
    slot.flags.store(0, Ordering::Release);
    slot.overloads.store(0, Ordering::Release);
    LISTENER_SLOT_POOL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push_back(slot);
}

/// `kAudioDeviceProcessorOverload` listener: usually invoked on CoreAudio's IO
/// thread — ONLY increments the slot's atomic overload counter and NEVER takes
/// a lock, allocates, or wakes the control thread (MT-D5 §2.9, §5 AU-1c test 5).
unsafe extern "C" fn overload_listener(
    _in_object_id: AudioObjectID,
    _in_number_addresses: u32,
    _in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> OSStatus {
    if !in_client_data.is_null() {
        // SAFETY: `in_client_data` always points to a never-freed `'static`
        // `StaticListenerSlot`, so late/in-flight callbacks can never UAF.
        let slot = unsafe { &*in_client_data.cast::<StaticListenerSlot>() };
        if slot.active.load(Ordering::Acquire) {
            slot.overloads.fetch_add(1, Ordering::Relaxed);
        }
    }
    0
}

/// System/device property listener: sets atomic flags and unparks control.
unsafe extern "C" fn hardware_listener(
    _in_object_id: AudioObjectID,
    in_number_addresses: u32,
    in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> OSStatus {
    if in_client_data.is_null() || in_addresses.is_null() {
        return 0;
    }
    // SAFETY: CoreAudio guarantees `in_addresses` has `in_number_addresses`
    // elements, and `in_client_data` always points to a never-freed `'static`
    // `StaticListenerSlot`.
    let slot = unsafe { &*in_client_data.cast::<StaticListenerSlot>() };
    if !slot.active.load(Ordering::Acquire) {
        return 0;
    }
    let addrs = unsafe { core::slice::from_raw_parts(in_addresses, in_number_addresses as usize) };
    let mut mask = 0_u32;
    for addr in addrs {
        match addr.m_selector {
            K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE => mask |= FLAG_DEFAULT_DEVICE,
            K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE => mask |= FLAG_RATE_CHANGED,
            K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE => mask |= FLAG_DEVICE_ALIVE,
            K_AUDIO_HARDWARE_PROPERTY_SERVICE_RESTARTED => mask |= FLAG_SERVICE_RESTARTED,
            _ => {}
        }
    }
    if mask != 0 && slot.active.load(Ordering::Acquire) {
        slot.flags.fetch_or(mask, Ordering::AcqRel);
        let guard = slot
            .control_thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.active.load(Ordering::Acquire)
            && let Some(thread) = guard.as_ref()
        {
            thread.unpark();
        }
    }
    0
}

// ---------------------------------------------------------------------------
// CoreAudio HAL query helpers (control-thread only)
// ---------------------------------------------------------------------------

const fn prop_addr(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        m_selector: selector,
        m_scope: scope,
        m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    }
}

fn get_prop_u32(object: AudioObjectID, addr: AudioObjectPropertyAddress) -> Option<u32> {
    let mut val: u32 = 0;
    let mut size = core::mem::size_of::<u32>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &raw const addr,
            0,
            ptr::null(),
            &raw mut size,
            (&raw mut val).cast(),
        )
    };
    (status == 0 && size == core::mem::size_of::<u32>() as u32).then_some(val)
}

fn get_prop_f64(object: AudioObjectID, addr: AudioObjectPropertyAddress) -> Option<f64> {
    let mut val: f64 = 0.0;
    let mut size = core::mem::size_of::<f64>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &raw const addr,
            0,
            ptr::null(),
            &raw mut size,
            (&raw mut val).cast(),
        )
    };
    (status == 0 && size == core::mem::size_of::<f64>() as u32 && val.is_finite()).then_some(val)
}

fn frames_to_ns(frames: u32, sample_rate: u32) -> u64 {
    let rate = u128::from(sample_rate.max(1));
    ((u128::from(frames) * 1_000_000_000) / rate) as u64
}

fn read_output_stream_latency_frames(device: AudioObjectID) -> u32 {
    let addr = prop_addr(
        K_AUDIO_DEVICE_PROPERTY_STREAMS,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
    );
    let mut size: u32 = 0;
    let status = unsafe {
        AudioObjectGetPropertyDataSize(device, &raw const addr, 0, ptr::null(), &raw mut size)
    };
    if status != 0 || size < core::mem::size_of::<AudioObjectID>() as u32 {
        return 0;
    }
    let count = (size as usize) / core::mem::size_of::<AudioObjectID>();
    let mut streams = vec![0_u32; count];
    let mut actual_size = (count * core::mem::size_of::<AudioObjectID>()) as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &raw const addr,
            0,
            ptr::null(),
            &raw mut actual_size,
            streams.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return 0;
    }
    let got = (actual_size as usize) / core::mem::size_of::<AudioObjectID>();
    let mut max_frames = 0_u32;
    for &stream_id in streams.iter().take(got) {
        if let Some(f) = get_prop_u32(
            stream_id,
            prop_addr(
                K_AUDIO_STREAM_PROPERTY_LATENCY,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
        ) {
            max_frames = max_frames.max(f);
        }
    }
    max_frames
}

// ---------------------------------------------------------------------------
// `MacosHal` (`HalClient` implementation)
// ---------------------------------------------------------------------------

struct MacosHal {
    unit: AudioUnit,
    unit_initialized: bool,
    render_ctx: *mut io_cb::RenderCtx,
    listener_slot: Option<&'static StaticListenerSlot>,
    shared: Arc<Shared>,
    epoch_host_ns: Arc<AtomicU64>,
    out_latency_ns: Arc<AtomicU64>,
    diag: Arc<MacosDiag>,
    system_listeners_registered: bool,
    attached_device: Option<AudioObjectID>,
}

// SAFETY: `MacosHal` is constructed on `Audio::open` and moved once to the
// single control thread, which exclusively mutates `unit`, listeners, and
// frees `render_ctx` only after AUHAL disposal (`listener_slot` is `'static`).
unsafe impl Send for MacosHal {}

impl MacosHal {
    fn open(shared: Arc<Shared>) -> Option<Self> {
        let desc = AudioComponentDescription {
            component_type: K_AUDIO_UNIT_TYPE_OUTPUT,
            component_sub_type: K_AUDIO_UNIT_SUBTYPE_DEFAULT_OUTPUT,
            component_manufacturer: K_AUDIO_UNIT_MANUFACTURER_APPLE,
            component_flags: 0,
            component_flags_mask: 0,
        };
        let comp = unsafe { AudioComponentFindNext(ptr::null_mut(), &raw const desc) };
        if comp.is_null() {
            return None;
        }
        let mut unit: AudioUnit = ptr::null_mut();
        let status = unsafe { AudioComponentInstanceNew(comp, &raw mut unit) };
        if status != 0 || unit.is_null() {
            return None;
        }

        let (timebase_numer, timebase_denom) = mach_timebase();
        let initial_rate = get_prop_u32(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            prop_addr(
                K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
        )
        .filter(|&id| id != K_AUDIO_OBJECT_UNKNOWN)
        .filter(|&dev| {
            get_prop_u32(
                dev,
                prop_addr(
                    K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE,
                    K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                ),
            )
            .is_some_and(|v| v != 0)
        })
        .and_then(|dev| {
            get_prop_f64(
                dev,
                prop_addr(
                    K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
                    K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                ),
            )
        })
        .filter(|&r| r >= 1.0 && r <= f64::from(MAX_SAMPLE_RATE))
        .map_or(48_000, |r| r.round() as u32);
        let epoch_host_ns = Arc::new(AtomicU64::new(
            HostClock::sample().to_host_ns(timing_epoch()),
        ));
        let out_latency_ns = Arc::new(AtomicU64::new(0));
        let diag = Arc::clone(&shared.macos_diag);
        let listener_slot = acquire_listener_slot();

        let render_ctx = Box::into_raw(Box::new(io_cb::RenderCtx {
            shared: Arc::clone(&shared),
            core: AudioCore::new(initial_rate),
            timebase_numer,
            timebase_denom,
            epoch_host_ns: Arc::clone(&epoch_host_ns),
            out_latency_ns: Arc::clone(&out_latency_ns),
            diag: Arc::clone(&diag),
            listener_slot,
        }));

        let cb_struct = AURenderCallbackStruct {
            input_proc: Some(io_cb::render_callback),
            input_proc_ref_con: render_ctx.cast(),
        };
        let cb_status = unsafe {
            AudioUnitSetProperty(
                unit,
                K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK,
                K_AUDIO_UNIT_SCOPE_INPUT,
                0,
                (&raw const cb_struct).cast(),
                core::mem::size_of::<AURenderCallbackStruct>() as u32,
            )
        };
        if cb_status != 0 {
            unsafe {
                let _ = AudioComponentInstanceDispose(unit);
                drop(Box::from_raw(render_ctx));
            }
            release_listener_slot(listener_slot);
            return None;
        }

        Some(Self {
            unit,
            unit_initialized: false,
            render_ctx,
            listener_slot: Some(listener_slot),
            shared,
            epoch_host_ns,
            out_latency_ns,
            diag,
            system_listeners_registered: false,
            attached_device: None,
        })
    }

    #[inline]
    fn listener_client_data(&self) -> *mut c_void {
        self.listener_slot.map_or(ptr::null_mut(), |slot| {
            core::ptr::from_ref(slot).cast_mut().cast()
        })
    }

    fn unregister_system_listeners(&mut self) {
        let client_data = self.listener_client_data();
        if !self.system_listeners_registered || client_data.is_null() {
            return;
        }
        let addrs = [
            prop_addr(
                K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
            prop_addr(
                K_AUDIO_HARDWARE_PROPERTY_SERVICE_RESTARTED,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
        ];
        for addr in &addrs {
            unsafe {
                let _ = AudioObjectRemovePropertyListener(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    addr,
                    hardware_listener,
                    client_data,
                );
            }
        }
        self.system_listeners_registered = false;
    }

    fn read_unit_latency_ns(&self) -> u64 {
        if self.unit.is_null() {
            return 0;
        }
        let mut secs: f64 = 0.0;
        let mut size = core::mem::size_of::<f64>() as u32;
        let status = unsafe {
            AudioUnitGetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_LATENCY,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                (&raw mut secs).cast(),
                &raw mut size,
            )
        };
        if status == 0 && secs.is_finite() && secs > 0.0 {
            (secs * 1e9).round() as u64
        } else {
            0
        }
    }

    fn start_unit_status(&mut self) -> Result<(), OSStatus> {
        if self.unit.is_null() {
            return Err(-1);
        }
        if !self.unit_initialized {
            let init_status = unsafe { AudioUnitInitialize(self.unit) };
            if init_status != 0 {
                return Err(init_status);
            }
            self.unit_initialized = true;
        }
        // Sample `HostClock` at each start so `epoch_host_ns` stays tight
        // (MT-D5 §2.5).
        let (pair, bracket_ns) = HostClock::sample_with_bracket();
        let epoch_ns = pair.to_host_ns(timing_epoch());
        self.epoch_host_ns.store(epoch_ns, Ordering::Release);
        self.diag
            .last_start_bracket_ns
            .store(bracket_ns, Ordering::Relaxed);

        let status = unsafe { AudioOutputUnitStart(self.unit) };
        if status == 0 { Ok(()) } else { Err(status) }
    }
}

impl HalClient for MacosHal {
    fn take_listener_flags(&mut self) -> u32 {
        self.sync_overloads();
        self.listener_slot
            .map_or(0, |slot| slot.flags.swap(0, Ordering::AcqRel))
    }

    fn sync_overloads(&mut self) {
        if let Some(slot) = self.listener_slot {
            let ov = slot.overloads.swap(0, Ordering::Relaxed);
            if ov > 0 {
                self.shared
                    .protocol
                    .stats
                    .overloads
                    .fetch_add(ov, Ordering::Relaxed);
            }
        }
    }

    fn set_control_thread(&mut self, thread: Thread) {
        if let Some(slot) = self.listener_slot {
            {
                let mut guard = slot
                    .control_thread
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = Some(thread.clone());
            }
            if slot.flags.load(Ordering::Acquire) != 0 {
                thread.unpark();
            }
        }
    }

    fn set_initial_core_rate(&mut self, sample_rate: u32) {
        // SAFETY: Called exclusively during `HalBackend::new` before AUHAL has
        // ever been started, so no IO callback accesses `render_ctx`.
        if !self.render_ctx.is_null() {
            unsafe {
                (*self.render_ctx).core.set_sample_rate(sample_rate);
            }
        }
    }

    fn default_output_device(&self) -> Option<u32> {
        let id = get_prop_u32(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            prop_addr(
                K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
        )?;
        (id != K_AUDIO_OBJECT_UNKNOWN).then_some(id)
    }

    fn device_is_alive(&self, device: u32) -> bool {
        get_prop_u32(
            device,
            prop_addr(
                K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
        )
        .is_some_and(|v| v != 0)
    }

    fn nominal_sample_rate(&self, device: u32) -> Option<u32> {
        let rate_f = get_prop_f64(
            device,
            prop_addr(
                K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
        )?;
        if rate_f >= 1.0 && rate_f <= f64::from(MAX_SAMPLE_RATE) {
            Some(rate_f.round() as u32)
        } else {
            None
        }
    }

    fn request_buffer_frames(&mut self, device: u32, wanted: u32) -> u32 {
        let mut clamped = wanted.max(1);
        let range_addr = prop_addr(
            K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE_RANGE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        let mut range = AudioValueRange {
            m_minimum: 0.0,
            m_maximum: 0.0,
        };
        let mut range_size = core::mem::size_of::<AudioValueRange>() as u32;
        let range_status = unsafe {
            AudioObjectGetPropertyData(
                device,
                &raw const range_addr,
                0,
                ptr::null(),
                &raw mut range_size,
                (&raw mut range).cast(),
            )
        };
        if range_status == 0
            && range.m_minimum.is_finite()
            && range.m_maximum.is_finite()
            && range.m_maximum >= range.m_minimum
            && range.m_minimum >= 1.0
        {
            clamped = (f64::from(clamped)
                .clamp(range.m_minimum, range.m_maximum)
                .round() as u32)
                .max(1);
        }

        let size_addr = prop_addr(
            K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        unsafe {
            let _ = AudioObjectSetPropertyData(
                device,
                &raw const size_addr,
                0,
                ptr::null(),
                core::mem::size_of::<u32>() as u32,
                (&raw const clamped).cast(),
            );
        }
        // Always read back the buffer size actually in effect (MT-D5 §2.9).
        get_prop_u32(device, size_addr).unwrap_or(clamped).max(1)
    }

    fn read_latency(&self, device: u32, sample_rate: u32, buffer_frames: u32) -> OutputLatency {
        let device_frames = get_prop_u32(
            device,
            prop_addr(
                K_AUDIO_DEVICE_PROPERTY_LATENCY,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            ),
        )
        .unwrap_or(0);
        let stream_frames = read_output_stream_latency_frames(device);
        let safety_frames = get_prop_u32(
            device,
            prop_addr(
                K_AUDIO_DEVICE_PROPERTY_SAFETY_OFFSET,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            ),
        )
        .unwrap_or(0);
        let device_ns = frames_to_ns(device_frames, sample_rate);
        let stream_ns = frames_to_ns(stream_frames, sample_rate);
        let unit_ns = self.read_unit_latency_ns();
        let safety_offset_ns = frames_to_ns(safety_frames, sample_rate);
        // Safety offset is intentionally excluded from `out_latency_ns` (MT-D5 §2.5).
        let out_latency_ns = device_ns.saturating_add(stream_ns).saturating_add(unit_ns);
        self.out_latency_ns.store(out_latency_ns, Ordering::Release);
        OutputLatency {
            device_ns,
            stream_ns,
            unit_ns,
            safety_offset_ns,
            out_latency_ns,
            buffer_frames,
            sample_rate,
        }
    }

    fn register_system_listeners(&mut self) {
        let client_data = self.listener_client_data();
        if client_data.is_null() {
            return;
        }
        // Remove first so re-registration after `ServiceRestarted` never
        // duplicates listeners.
        self.unregister_system_listeners();
        let addrs = [
            prop_addr(
                K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
            prop_addr(
                K_AUDIO_HARDWARE_PROPERTY_SERVICE_RESTARTED,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
        ];
        for addr in &addrs {
            unsafe {
                let _ = AudioObjectAddPropertyListener(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    addr,
                    hardware_listener,
                    client_data,
                );
            }
        }
        self.system_listeners_registered = true;
    }

    fn attach_device_listeners(&mut self, device: u32) {
        let client_data = self.listener_client_data();
        if client_data.is_null() || device == K_AUDIO_OBJECT_UNKNOWN {
            return;
        }
        if let Some(prev) = self.attached_device {
            self.detach_device_listeners(prev);
        }
        let rate_addr = prop_addr(
            K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        let alive_addr = prop_addr(
            K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        let overload_addr = prop_addr(
            K_AUDIO_DEVICE_PROCESSOR_OVERLOAD,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        unsafe {
            let _ = AudioObjectAddPropertyListener(
                device,
                &raw const rate_addr,
                hardware_listener,
                client_data,
            );
            let _ = AudioObjectAddPropertyListener(
                device,
                &raw const alive_addr,
                hardware_listener,
                client_data,
            );
            let _ = AudioObjectAddPropertyListener(
                device,
                &raw const overload_addr,
                overload_listener,
                client_data,
            );
        }
        self.attached_device = Some(device);
    }

    fn detach_device_listeners(&mut self, device: u32) {
        let client_data = self.listener_client_data();
        if client_data.is_null() || device == K_AUDIO_OBJECT_UNKNOWN {
            return;
        }
        let rate_addr = prop_addr(
            K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        let alive_addr = prop_addr(
            K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        let overload_addr = prop_addr(
            K_AUDIO_DEVICE_PROCESSOR_OVERLOAD,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        unsafe {
            let _ = AudioObjectRemovePropertyListener(
                device,
                &raw const rate_addr,
                hardware_listener,
                client_data,
            );
            let _ = AudioObjectRemovePropertyListener(
                device,
                &raw const alive_addr,
                hardware_listener,
                client_data,
            );
            let _ = AudioObjectRemovePropertyListener(
                device,
                &raw const overload_addr,
                overload_listener,
                client_data,
            );
        }
        if self.attached_device == Some(device) {
            self.attached_device = None;
        }
    }

    fn set_sleeping_is_allowed(&mut self, allowed: bool) -> bool {
        let val: u32 = u32::from(allowed);
        let addr = prop_addr(
            K_AUDIO_HARDWARE_PROPERTY_SLEEPING_IS_ALLOWED,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        );
        let status = unsafe {
            AudioObjectSetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &raw const addr,
                0,
                ptr::null(),
                core::mem::size_of::<u32>() as u32,
                (&raw const val).cast(),
            )
        };
        status == 0
    }

    fn read_ui_sounds(&self) -> bool {
        read_macos_ui_sounds()
    }

    fn apply_stream_format(&mut self, sample_rate: u32) -> Result<(), ()> {
        if self.unit.is_null() {
            return Err(());
        }
        if self.unit_initialized {
            unsafe {
                let _ = AudioUnitUninitialize(self.unit);
            }
            self.unit_initialized = false;
        }
        let asbd = AudioStreamBasicDescription {
            m_sample_rate: f64::from(sample_rate.max(1)),
            m_format_id: K_AUDIO_FORMAT_LINEAR_PCM,
            m_format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT
                | K_AUDIO_FORMAT_FLAG_IS_PACKED
                | K_AUDIO_FORMAT_FLAG_IS_NON_INTERLEAVED,
            m_bytes_per_packet: 4,
            m_frames_per_packet: 1,
            m_bytes_per_frame: 4,
            m_channels_per_frame: 2,
            m_bits_per_channel: 32,
            m_reserved: 0,
        };
        let fmt_status = unsafe {
            AudioUnitSetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                K_AUDIO_UNIT_SCOPE_INPUT,
                0,
                (&raw const asbd).cast(),
                core::mem::size_of::<AudioStreamBasicDescription>() as u32,
            )
        };
        if fmt_status != 0 {
            return Err(());
        }
        let max_frames = MAX_FRAMES_PER_SLICE;
        unsafe {
            let _ = AudioUnitSetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_MAX_FRAMES_PER_SLICE,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                (&raw const max_frames).cast(),
                core::mem::size_of::<u32>() as u32,
            );
        }
        let init_status = unsafe { AudioUnitInitialize(self.unit) };
        if init_status != 0 {
            return Err(());
        }
        self.unit_initialized = true;
        Ok(())
    }

    fn start_unit(&mut self) -> Result<(), ()> {
        self.start_unit_status().map_err(|_| ())
    }

    fn stop_unit(&mut self) {
        if !self.unit.is_null() {
            unsafe {
                let _ = AudioOutputUnitStop(self.unit);
            }
        }
    }

    fn dispose_unit(&mut self) {
        // Stop, uninitialize, and dispose AUHAL FIRST so no render callback or
        // IO-thread overload listener is actively firing when we detach
        // listeners and reclaim `render_ctx`.
        if !self.unit.is_null() {
            unsafe {
                let _ = AudioOutputUnitStop(self.unit);
                if self.unit_initialized {
                    let _ = AudioUnitUninitialize(self.unit);
                    self.unit_initialized = false;
                }
                let _ = AudioComponentInstanceDispose(self.unit);
            }
            self.unit = ptr::null_mut();
        }
        if let Some(dev) = self.attached_device.take() {
            self.detach_device_listeners(dev);
        }
        self.unregister_system_listeners();
        self.sync_overloads();
        if let Some(slot) = self.listener_slot.take() {
            // Deactivate, detach the control thread handle, and recycle the
            // never-freed `'static` slot so any already-queued CoreAudio HAL
            // notification callback can never use-after-free.
            release_listener_slot(slot);
        }
        if !self.render_ctx.is_null() {
            // SAFETY: AUHAL unit is stopped, uninitialized, and disposed; no
            // further render callbacks can execute.
            unsafe {
                drop(Box::from_raw(self.render_ctx));
            }
            self.render_ctx = ptr::null_mut();
        }
    }
}

impl Drop for MacosHal {
    fn drop(&mut self) {
        self.dispose_unit();
    }
}

/// Result of `macos_probe_stop_barrier` (MT-D5 §5 AU-1c test 10, §8).
#[cfg(any(test, feature = "testing"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopBarrierReport {
    pub cycles_completed: usize,
    pub violations: usize,
    pub min_margin_ns: i64,
    pub max_stop_ns: u64,
    pub break_reason: Option<&'static str>,
    pub last_os_status: i32,
}

/// Reads the macOS built-in output device's latency terms (`device_ns`,
/// `stream_ns`, `unit_ns = 0`, `safety_offset_ns`, `out_latency_ns`) without
/// changing the user's system default output device (MT-D5 §5 AU-1c test 9).
#[cfg(any(test, feature = "testing"))]
pub(crate) fn read_builtin_output_latency() -> Option<OutputLatency> {
    let addr = prop_addr(
        K_AUDIO_HARDWARE_PROPERTY_DEVICES,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    );
    let mut size: u32 = 0;
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &raw const addr,
            0,
            ptr::null(),
            &raw mut size,
        )
    };
    if status != 0 || size < core::mem::size_of::<AudioObjectID>() as u32 {
        return None;
    }
    let count = (size as usize) / core::mem::size_of::<AudioObjectID>();
    let mut devices = vec![0_u32; count];
    let mut actual_size = (count * core::mem::size_of::<AudioObjectID>()) as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &raw const addr,
            0,
            ptr::null(),
            &raw mut actual_size,
            devices.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return None;
    }
    let got = (actual_size as usize) / core::mem::size_of::<AudioObjectID>();
    for &dev in devices.iter().take(got) {
        let transport = get_prop_u32(
            dev,
            prop_addr(
                K_AUDIO_DEVICE_PROPERTY_TRANSPORT_TYPE,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            ),
        );
        if transport != Some(K_AUDIO_DEVICE_TRANSPORT_TYPE_BUILT_IN) {
            continue;
        }
        // Check that this built-in device has at least one output stream.
        let streams_addr = prop_addr(
            K_AUDIO_DEVICE_PROPERTY_STREAMS,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
        );
        let mut s_size: u32 = 0;
        let s_status = unsafe {
            AudioObjectGetPropertyDataSize(
                dev,
                &raw const streams_addr,
                0,
                ptr::null(),
                &raw mut s_size,
            )
        };
        if s_status != 0 || s_size < core::mem::size_of::<AudioObjectID>() as u32 {
            continue;
        }
        return Some(read_device_latency_terms(dev));
    }
    None
}

/// Reads `dev`'s output latency terms at its nominal rate and buffer size
/// (`unit_ns = 0`: no unit is open), without opening or changing anything.
#[cfg(any(test, feature = "testing"))]
fn read_device_latency_terms(dev: AudioObjectID) -> OutputLatency {
    let rate = get_prop_f64(
        dev,
        prop_addr(
            K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        ),
    )
    .filter(|&r| r >= 1.0 && r <= f64::from(MAX_SAMPLE_RATE))
    .map_or(48_000, |r| r.round() as u32);
    let buffer_frames = get_prop_u32(
        dev,
        prop_addr(
            K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        ),
    )
    .unwrap_or(0);
    let device_frames = get_prop_u32(
        dev,
        prop_addr(
            K_AUDIO_DEVICE_PROPERTY_LATENCY,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
        ),
    )
    .unwrap_or(0);
    let stream_frames = read_output_stream_latency_frames(dev);
    let safety_frames = get_prop_u32(
        dev,
        prop_addr(
            K_AUDIO_DEVICE_PROPERTY_SAFETY_OFFSET,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
        ),
    )
    .unwrap_or(0);
    let device_ns = frames_to_ns(device_frames, rate);
    let stream_ns = frames_to_ns(stream_frames, rate);
    let safety_offset_ns = frames_to_ns(safety_frames, rate);
    OutputLatency {
        device_ns,
        stream_ns,
        unit_ns: 0,
        safety_offset_ns,
        out_latency_ns: device_ns.saturating_add(stream_ns),
        buffer_frames,
        sample_rate: rate,
    }
}

/// The default output device's id, name, transport type and latency terms
/// (F-766: a real-device proof records them before it measures), or `None`
/// with no default output.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn read_default_output() -> Option<(u32, String, u32, OutputLatency)> {
    let dev = read_default_output_id()?;
    let transport = get_prop_u32(
        dev,
        prop_addr(
            K_AUDIO_DEVICE_PROPERTY_TRANSPORT_TYPE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        ),
    )
    .unwrap_or(0);
    Some((
        dev,
        read_device_name(dev),
        transport,
        read_device_latency_terms(dev),
    ))
}

/// The default output device's id, or `None` with no default output.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn read_default_output_id() -> Option<u32> {
    get_prop_u32(
        K_AUDIO_OBJECT_SYSTEM_OBJECT,
        prop_addr(
            K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        ),
    )
    .filter(|&id| id != K_AUDIO_OBJECT_UNKNOWN)
}

/// `dev`'s name (`kAudioObjectPropertyName`), empty when it has none.
#[cfg(any(test, feature = "testing"))]
fn read_device_name(dev: AudioObjectID) -> String {
    let addr = prop_addr(
        K_AUDIO_OBJECT_PROPERTY_NAME,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    );
    let mut name: CFStringRef = ptr::null();
    let mut size = core::mem::size_of::<CFStringRef>() as u32;
    // SAFETY: `name` is one `CFStringRef` and `size` says so; on success the
    // HAL hands back a retained string, released below.
    let status = unsafe {
        AudioObjectGetPropertyData(
            dev,
            &raw const addr,
            0,
            ptr::null(),
            &raw mut size,
            (&raw mut name).cast(),
        )
    };
    if status != 0 || name.is_null() {
        return String::new();
    }
    let mut buf = [0_u8; 256];
    // SAFETY: `name` is a live CFString; `buf` is writable for its length,
    // and CFStringGetCString writes a NUL-terminated string within it or
    // reports failure.
    let ok = unsafe {
        CFStringGetCString(
            name,
            buf.as_mut_ptr().cast(),
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    // SAFETY: the HAL's copy is ours to release.
    unsafe { CFRelease(name) };
    if ok == 0 {
        return String::new();
    }
    core::ffi::CStr::from_bytes_until_nul(&buf)
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Runs `cycles` real-hardware `AudioOutputUnitStop` calls while a live-voice
/// callback is actively spinning for `spin_ns`, checking that `Stop` always
/// returns at or after the spinning callback's exit stamp (MT-D5 §5 AU-1c
/// test 10). Plays strictly at gain `0.0`.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn probe_stop_barrier(
    cycles: usize,
    spin_ns: u64,
    bank: &'static kui_types::sound::SoundBank,
    clip: crate::PcmClip,
) -> Option<StopBarrierReport> {
    use std::time::{Duration, Instant};

    use kui_frame::timings::stamp_ns;
    use kui_types::sound::{Sound, Source};

    let _ = timing_epoch();
    let shared = Arc::new(Shared::new(64, RunState::Stopped, 48_000));
    shared.protocol.gain_bits[Source::App as usize].store(0.0_f32.to_bits(), Ordering::Relaxed);
    shared.protocol.gain_bits[Source::Feel as usize].store(0.0_f32.to_bits(), Ordering::Relaxed);

    let mut hal = MacosHal::open(Arc::clone(&shared))?;
    let dev = hal.default_output_device()?;
    if !hal.device_is_alive(dev) {
        return None;
    }
    let _buf = hal.request_buffer_frames(dev, 128);
    let rate = hal.nominal_sample_rate(dev).unwrap_or(48_000).max(1);
    shared
        .banks
        .active_sample_rate
        .store(rate, Ordering::Release);
    if hal.apply_stream_format(rate).is_err() {
        return None;
    }
    let _ = shared.banks.load_pcm(&shared.protocol, bank, vec![clip]);
    let sound = Sound::new(bank, 0);

    let diag = Arc::clone(&shared.macos_diag);
    diag.spin_ns.store(spin_ns, Ordering::Release);

    let mut violations = 0usize;
    let mut min_margin_ns = i64::MAX;
    let mut max_stop_ns = 0u64;
    let mut completed = 0usize;
    let mut break_reason = None;
    let mut last_os_status = 0i32;

    for _ in 0..cycles {
        shared
            .protocol
            .run_state
            .0
            .store(RunState::Running as u8, Ordering::Release);
        let bank_idx = shared.protocol.find_bank_index(bank).unwrap_or(0);
        let cmd = crate::ring::Command::play(
            0,
            core::ptr::from_ref(bank) as usize as u64,
            sound.slot(),
            bank_idx,
            false,
            Source::App,
        );
        let _ = shared.protocol.push_command(cmd);

        diag.in_spin.store(false, Ordering::Release);
        diag.last_exit_ns.store(0, Ordering::Release);
        if let Err(status) = hal.start_unit_status() {
            break_reason = Some("AudioOutputUnitStart");
            last_os_status = status;
            break;
        }

        // Wait until the real IO callback enters its spin section.
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while !diag.in_spin.load(Ordering::Acquire) {
            if Instant::now() >= wait_deadline {
                break;
            }
            core::hint::spin_loop();
        }
        if !diag.in_spin.load(Ordering::Acquire) {
            hal.stop_unit();
            break_reason = Some("wait_in_spin_timeout");
            break;
        }

        let t_stop0 = Instant::now();
        hal.stop_unit();
        let stop_ret_ns = stamp_ns(Instant::now());
        max_stop_ns = max_stop_ns.max(t_stop0.elapsed().as_nanos() as u64);

        let exit_ns = diag.last_exit_ns.load(Ordering::Acquire);
        let margin = (stop_ret_ns as i128 - exit_ns as i128)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        min_margin_ns = min_margin_ns.min(margin);
        if exit_ns == 0 || stop_ret_ns < exit_ns {
            violations += 1;
        }
        completed += 1;
    }

    diag.spin_ns.store(0, Ordering::Release);
    hal.dispose_unit();
    Some(StopBarrierReport {
        cycles_completed: completed,
        violations,
        min_margin_ns,
        max_stop_ns,
        break_reason,
        last_os_status,
    })
}

/// Opens the macOS AUHAL `DefaultOutput` backend (falling back cleanly to
/// `StubBackend` in `NoOutput` if `DefaultOutput` cannot be instantiated).
#[cfg(not(feature = "force-stub"))]
pub(crate) fn open_macos_backend(
    shared: Arc<Shared>,
    config: crate::AudioConfig,
) -> (RunState, Box<dyn crate::AudioBackend>) {
    let Some(hal) = MacosHal::open(Arc::clone(&shared)) else {
        return (
            RunState::NoOutput,
            Box::new(crate::platform::stub::StubBackend),
        );
    };
    let (state, backend) = crate::platform::HalBackend::new(hal, shared, config.frames);
    (state, Box::new(backend))
}

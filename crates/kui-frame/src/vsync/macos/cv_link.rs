//! CVDisplayLink, the fallback vsync source.
//!
//! Used before macOS 14 or when the view link fails. It is deprecated in
//! macOS 15 and kept as a fallback only. `objc2-core-video` is not in
//! Cargo.lock, so these are hand-written CoreVideo bindings, after GPUI's
//! `platform/mac/display_link.rs` (Apache-2.0).
//!
//! One shared link per display. A [`CvDisplayLink`] is one window's
//! registration on the `CvRegistry`'s link for its display. The link runs
//! while any registration on it runs, so idle windows take no callbacks,
//! and dropping a registration frees its sink at once. When a display's
//! last registration leaves, its link is stopped and parked, and the next
//! display that needs a link reuses a parked one
//! (`CVDisplayLinkSetCurrentCGDisplay`) before a new one is created. Every
//! link is made for all the active displays, so that a parked one can be
//! pointed at any of them. One that still refuses a display stays parked
//! for a display it can serve, and the refused display gets a new link.
//! [`CvRetarget`] moves a registration when its window changes display.
//!
//! Links and their callback contexts are never released. CVDisplayLink.h
//! documents no guarantee that `CVDisplayLinkStop` waits for a running
//! callback, and no counter inside a context can prove that CoreVideo has
//! left the callback or is done with the link. Keeping them is the simplest
//! provably safe choice. A link is made only for a display that has none
//! and that every parked link refuses, so the registry normally holds one
//! link for each display that had CV windows at once, and each such refusal
//! adds one. A process that keeps meeting new displays (a monitor that
//! comes back under a new id at each dock) therefore grows the pool, up to
//! `MAX_LINKS` (16) links and as many contexts, in use and parked
//! together. Past that no link is made: the registration or retarget fails
//! with `kCVReturnAllocationFailed`, the host's fallback takes the window
//! (the deadline grid; a failed retarget leaves it on its old link), and
//! the links already made keep serving the displays they take.
//!
//! Ticks anchor on `inOutputTime`'s vsync grid: V(k) is the grid vsync at
//! or before the callback, with a 50 µs numerical tolerance
//! (`latest_vsync_ns`), or the one before it when `inNow.videoTime` names
//! that one (`frame_vsync_ns`). Measured on macOS 27 (the 120 Hz panel),
//! V(k) is two periods before the output, V(k+1) = `inOutputTime − T` is
//! an `NSScreen` display link's `targetTimestamp` within 10 µs, and the
//! callback runs 0.50 to 0.74 T after V(k). Its tick is late by design
//! (`TickArrival::Late`): a CV window's FrameScheduler starts each slot at
//! its extrapolated V(k), and the tick only re-anchors the grid.
//!
//! A tick's period is the stamps' nominal period (`stamp_period`), not a
//! measured one. On a display whose measured grid differs from it, a
//! tick's vsync and target are off by at most that difference for each
//! period between the vsync and the output. The error does not grow while
//! the link ticks, because the FrameScheduler re-anchors on every accepted
//! tick; it adds up only over the slots the scheduler extrapolates without
//! one, as while the link is stopped (`an_active_link_ticks_at_a_display_rate`
//! prints both periods).
//!
//! `CVDisplayLinkStart` and `CVDisplayLinkStop` run on a control thread of
//! their own, `kui-cv-ctl` (`CvControl`), in the order asked for. They never
//! run on the caller's thread, nor on the link run loop: a stop can wait
//! most of a frame for the display link's own thread (`CoreVideo::stop`),
//! which would hold the link thread with its registry locked, or every
//! tick that the view links deliver on that run loop. Two waits for a stop
//! are left. A registration or a retarget that tries a parked link, for a
//! display with no source, waits for the start or stop in progress, and
//! holds the registry while it does (`LINK_CALLS`). And the control thread
//! is one for every link and makes one call at a time, so a start or stop
//! asked for while another display's link is being stopped is made after
//! that stop, up to about one period of that display later. No caller
//! waits for it: a window whose link's start waits is paced from its
//! extrapolated grid until the link ticks, and a link whose stop waits
//! goes on calling back, with no sink to tick, for as long
//! (`CvControl::global`). The control thread is spawned with the first
//! registry, sleeps in a channel receive while nothing is asked of it, and
//! lives for the process. A registration's ticks still end before its
//! `stop` returns, because its sink is removed under the callback's lock.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use super::RunState;
use super::host_time::{HostClock, host_now_ns, mach_ticks_to_host_ns};
use crate::link_thread::AbortOnPanic;
use crate::vsync::{DEFAULT_PERIOD, LinkError, sanitize_period};
use crate::{LinkSink, LinkTick, VsyncKind, VsyncSource};

type CvDisplayLinkRef = *mut c_void;
type CvReturn = i32;
const CV_RETURN_SUCCESS: CvReturn = 0;
/// `kCVReturnAllocationFailed` (CoreVideo `CVReturn.h:67`, "lack of
/// resources"): what a link creation past [`MAX_LINKS`] fails with.
const CV_RETURN_ALLOCATION_FAILED: CvReturn = -6662;
/// `kCVReturnDisplayLinkAlreadyRunning` (CoreVideo `CVReturn.h:72`): what
/// `CVDisplayLinkStart` reports for a link that already runs (measured).
const CV_RETURN_DISPLAY_LINK_ALREADY_RUNNING: CvReturn = -6671;
/// `kCVTimeStampVideoTimeValid` (CoreVideo `CVBase.h:353`).
const CV_VIDEO_TIME_VALID: u64 = 1 << 0;
/// `kCVTimeStampHostTimeValid` (CoreVideo `CVBase.h`).
const CV_HOST_TIME_VALID: u64 = 1 << 1;
/// `kCVTimeStampVideoRefreshPeriodValid` (CoreVideo `CVBase.h`).
const CV_REFRESH_PERIOD_VALID: u64 = 1 << 3;
/// `kCVTimeIsIndefinite` (CoreVideo `CVBase.h:296`).
const CV_TIME_IS_INDEFINITE: i32 = 1 << 0;

/// How far after `inNow` a grid vsync may lie and still count as `inNow`'s
/// own (host ns): 50 µs.
///
/// Only numerical error needs it. Where `inNow.hostTime` is a frame start
/// (CVBase.h:317) it is on the output's grid, but three errors move it off:
/// - the period truncated to whole ns: under 1 ns per period;
/// - `mach_ticks_to_host_ns` flooring each stamp: under 1 ns each;
/// - the display's drift from its nominal period (`rateScalar`, CVBase.h:319,
///   is not 1), which dividing by the nominal period multiplies by the
///   periods between `inNow` and the output: 0.1% over 3 periods at 120 Hz
///   is 25 µs.
///
/// 50 µs covers twice that. It is a fifth of the FrameScheduler's 250 µs
/// tick-jitter tolerance, so a vsync snapped forward by it is one the
/// scheduler already treats as the current tick, and the most it can delay
/// a frame is 50 µs. A quarter-period slack would promote a callback
/// delayed by more than 3/4 of a period into the next, future, slot.
///
/// Where `inNow.hostTime` is not a frame start, the tolerance has nothing
/// to correct. Measured on macOS 27 (the 120 Hz panel): CoreVideo stamps
/// `inNow`, host and video time, when the callback wakes, 1.26 to 1.50
/// periods before `inOutputTime`, and the two stamps' `videoTime`s are
/// exactly 2 periods apart; a wake the OS delays is stamped where it lands,
/// and only `inOutputTime` is stale. V(k) is then the grid vsync two
/// periods before the output, 0.50 to 0.74 T before the callback: the
/// frame start that `inNow.videoTime` names. A wake within the tolerance
/// before the next vsync would snap forward onto that vsync, which has not
/// happened yet (seen once, 42 µs before it, on a callback thread a probe
/// had starved); [`frame_vsync_ns`] keeps the frame `inNow.videoTime` names
/// instead (`an_active_link_ticks_at_a_display_rate` checks the gap and
/// prints each run's wake distance).
const SNAP_TOLERANCE_NS: u64 = 50_000;

/// `CVSMPTETime` (CoreVideo `CVBase.h`); kept only for the layout.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
#[allow(dead_code)]
pub(crate) struct CvSmpteTime {
    subframes: i16,
    subframe_divisor: i16,
    counter: u32,
    kind: u32,
    flags: u32,
    hours: i16,
    minutes: i16,
    seconds: i16,
    frames: i16,
}

/// `CVTimeStamp` (CoreVideo `CVBase.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
#[allow(dead_code)]
pub(crate) struct CvTimeStamp {
    pub(crate) version: u32,
    pub(crate) video_time_scale: i32,
    pub(crate) video_time: i64,
    pub(crate) host_time: u64,
    pub(crate) rate_scalar: f64,
    pub(crate) video_refresh_period: i64,
    pub(crate) smpte_time: CvSmpteTime,
    pub(crate) flags: u64,
    pub(crate) reserved: u64,
}

/// `CVTime` (CoreVideo `CVBase.h:299-304`). CoreVideo constructs it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
#[allow(dead_code)]
pub(crate) struct CvTime {
    pub(crate) time_value: i64,
    pub(crate) time_scale: i32,
    pub(crate) flags: i32,
}

type CvOutputCallback = unsafe extern "C" fn(
    CvDisplayLinkRef,
    *const CvTimeStamp,
    *const CvTimeStamp,
    u64,
    *mut u64,
    *mut c_void,
) -> CvReturn;

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVDisplayLinkCreateWithCGDisplay(
        display_id: u32,
        link_out: *mut CvDisplayLinkRef,
    ) -> CvReturn;
    fn CVDisplayLinkCreateWithActiveCGDisplays(link_out: *mut CvDisplayLinkRef) -> CvReturn;
    fn CVDisplayLinkSetCurrentCGDisplay(link: CvDisplayLinkRef, display_id: u32) -> CvReturn;
    fn CVDisplayLinkGetNominalOutputVideoRefreshPeriod(link: CvDisplayLinkRef) -> CvTime;
    fn CVDisplayLinkSetOutputCallback(
        link: CvDisplayLinkRef,
        callback: CvOutputCallback,
        context: *mut c_void,
    ) -> CvReturn;
    fn CVDisplayLinkStart(link: CvDisplayLinkRef) -> CvReturn;
    fn CVDisplayLinkStop(link: CvDisplayLinkRef) -> CvReturn;
    fn CVDisplayLinkRelease(link: CvDisplayLinkRef);
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A timestamp's nominal refresh period, when it is flagged valid.
///
/// `videoRefreshPeriod / videoTimeScale`, when the stamp sets
/// `kCVTimeStampVideoRefreshPeriodValid` (CVBase.h:356) and both are
/// positive. An unflagged stamp's fields are never read: they can hold
/// another mode's stale values.
fn refresh_period(stamp: &CvTimeStamp) -> Option<Duration> {
    if stamp.flags & CV_REFRESH_PERIOD_VALID == 0
        || stamp.video_refresh_period <= 0
        || stamp.video_time_scale <= 0
    {
        return None;
    }
    let nanos = stamp.video_refresh_period as u128 * 1_000_000_000 / stamp.video_time_scale as u128;
    Some(Duration::from_nanos(nanos as u64))
}

/// A link's nominal refresh period, when CoreVideo knows it
/// (`CVDisplayLinkGetNominalOutputVideoRefreshPeriod`, CVDisplayLink.h:176-182).
///
/// `timeValue / timeScale` seconds, unless it is flagged indefinite
/// (`kCVTimeIsIndefinite`) or not positive. The header's example is NTSC's
/// 1001/60000; the ProMotion panel reports 199999/24000000 (measured).
fn cv_time_period(time: CvTime) -> Option<Duration> {
    if time.flags & CV_TIME_IS_INDEFINITE != 0 || time.time_value <= 0 || time.time_scale <= 0 {
        return None;
    }
    let nanos = time.time_value as u128 * 1_000_000_000 / time.time_scale as u128;
    Some(sanitize_period(Duration::from_nanos(nanos as u64)))
}

/// V(k) in host ns: the latest vsync on the output's grid at or before
/// `now_ns`.
///
/// The grid is `output_ns − n·period_ns`, and the result is at least one
/// period before the output. When `now_ns` is a frame start (CVBase.h:317)
/// it is on the grid itself, but numerical error puts it a few ns to µs
/// more than a whole number of periods before the output, so a grid point
/// up to [`SNAP_TOLERANCE_NS`] after `now_ns` still counts as `now_ns`'s
/// own. There is no larger slack: however late the callback, a grid point
/// more than the tolerance after `now_ns` is never reported. On macOS 27
/// `now_ns` measured as the callback's wake time instead (see
/// [`SNAP_TOLERANCE_NS`]); the result is then the grid vsync before the
/// callback, which [`frame_vsync_ns`] checks against `inNow.videoTime`. A
/// starved callback whose output already passed gets
/// `output_ns − period_ns`, which can lie periods behind the callback. The
/// FrameScheduler drops such a stale tick when it names no slot after its
/// last tick's, and otherwise re-anchors its grid on it, which moves no slot
/// start and gives no produced slot a second frame; kui's link-slot
/// accountant ignores one half a slot or more before its anchor.
fn latest_vsync_ns(output_ns: u64, now_ns: u64, period_ns: u64) -> u64 {
    let period_ns = period_ns.max(1);
    let periods = output_ns
        .saturating_sub(now_ns)
        .saturating_sub(SNAP_TOLERANCE_NS)
        .div_ceil(period_ns)
        .max(1);
    output_ns.saturating_sub(periods.saturating_mul(period_ns))
}

/// The most periods between the frames `inNow` and `inOutputTime` name that
/// [`frames_ahead`] believes. Measured on macOS 27: always 2.
const MAX_FRAMES_AHEAD: u64 = 4;

/// How many periods after the frame `inNow.videoTime` names the output's
/// frame starts, when the stamps say so exactly.
///
/// A stamp's `videoTime` is the start of a frame (CVBase.h:317). Both
/// stamps must flag it valid (`kCVTimeStampVideoTimeValid`) on one time
/// scale, `inOutputTime` must flag its refresh period valid, and the gap
/// must be a whole number of that period, 1 to [`MAX_FRAMES_AHEAD`]. On
/// macOS 27 CoreVideo stamps `inNow` (host and video time) when the
/// callback wakes, so the frame it names is the one the wake fell in.
fn frames_ahead(now: &CvTimeStamp, output: &CvTimeStamp) -> Option<u64> {
    let video = |stamp: &CvTimeStamp| stamp.flags & CV_VIDEO_TIME_VALID != 0;
    if !video(now)
        || !video(output)
        || output.flags & CV_REFRESH_PERIOD_VALID == 0
        || now.video_time_scale != output.video_time_scale
        || output.video_time_scale <= 0
        || output.video_refresh_period <= 0
    {
        return None;
    }
    let gap = output.video_time.checked_sub(now.video_time)?;
    if gap % output.video_refresh_period != 0 {
        return None;
    }
    let frames = u64::try_from(gap / output.video_refresh_period).ok()?;
    (1..=MAX_FRAMES_AHEAD).contains(&frames).then_some(frames)
}

/// V(k) in host ns: the grid vsync at or before the callback
/// ([`latest_vsync_ns`]), or the one before it when `inNow.videoTime` names
/// that one (`frames` periods before the output, [`frames_ahead`]).
///
/// The grid floor snaps a wake up to [`SNAP_TOLERANCE_NS`] before a vsync
/// forward onto it. Where `inNow.hostTime` is the wake time (macOS 27), a
/// wake that close to a vsync still belongs to the frame before it, and its
/// `videoTime` says so. Every other measured callback names the floor's own
/// vsync. A named frame other than the floor's vsync or the one before it
/// is not believed.
fn frame_vsync_ns(output_ns: u64, now_ns: u64, period_ns: u64, frames: Option<u64>) -> u64 {
    let floor = latest_vsync_ns(output_ns, now_ns, period_ns);
    frames
        .map(|frames| output_ns.saturating_sub(frames.saturating_mul(period_ns)))
        .filter(|named| *named <= floor && named.saturating_add(period_ns) >= floor)
        .unwrap_or(floor)
}

/// The tick for a callback at `now_ns` whose output vsync is `output_ns`
/// (host ns), on a display with refresh period `period`.
///
/// V(k) is the latest vsync on the output's grid at or before `now_ns`
/// ([`latest_vsync_ns`]), or the one before when the stamps name it
/// (`frames`, [`frame_vsync_ns`]), and V(k+1) is one period later. With no
/// valid output time, `now_ns` stands in for V(k). A CVDisplayLink runs at
/// its display's current mode and takes no rate hint, so `period` is also
/// the tick's native period.
fn tick_on_output_grid(
    clock: &HostClock,
    now_ns: u64,
    output_ns: Option<u64>,
    frames: Option<u64>,
    period: Duration,
) -> LinkTick {
    let vsync_ns = output_ns.map_or(now_ns, |output_ns| {
        let period_ns = u64::try_from(period.as_nanos()).unwrap_or(u64::MAX);
        frame_vsync_ns(output_ns, now_ns, period_ns, frames)
    });
    let timestamp = clock.to_instant(vsync_ns);
    LinkTick {
        timestamp,
        target: timestamp + period,
        period,
        native_period: period,
    }
}

/// The refresh period a callback's stamps carry: `inOutputTime`'s when
/// flagged valid, else `inNow`'s when flagged valid.
///
/// `videoRefreshPeriod` is the nominal period of the display's current mode
/// (CVBase.h:320, `kCVTimeStampVideoRefreshPeriodValid` at `:356`). A
/// CVDisplayLink takes no rate hint, so this is the display's native period,
/// and it follows a mode change on the same display. Both stamps pass the
/// flag check in [`refresh_period`], so a stamp without the flag neither
/// times its tick nor replaces the nominal fallback. A flagged period under
/// `MIN_PERIOD` is no display's: the default stands in
/// ([`sanitize_period`]), for the tick and for the fallback alike, as the
/// FrameScheduler would take it.
fn stamp_period(now: &CvTimeStamp, output: &CvTimeStamp) -> Option<Duration> {
    refresh_period(output)
        .or_else(|| refresh_period(now))
        .map(sanitize_period)
}

/// A stamp's host time in host ns, when it is flagged valid
/// (`kCVTimeStampHostTimeValid`).
fn host_time_ns(stamp: &CvTimeStamp) -> Option<u64> {
    (stamp.flags & CV_HOST_TIME_VALID != 0).then(|| mach_ticks_to_host_ns(stamp.host_time))
}

/// The tick for one callback, anchored on `inOutputTime`'s vsync grid.
///
/// A stamp's `videoTime` is the start of a frame (CVBase.h:317), so
/// `inNow.hostTime` is on the grid when CoreVideo stamps it with the frame
/// start, a whole number of periods before `inOutputTime`, the display time
/// of a later frame. On macOS 27 it measured as the callback's wake time,
/// 1.26 to 1.50 periods before `inOutputTime` ([`SNAP_TOLERANCE_NS`]), and
/// V(k) is then the grid vsync before the callback, the frame
/// `inNow.videoTime` names ([`frame_vsync_ns`]). The callback runs 0.50 to
/// 0.74 T after V(k), so `VsyncKind::tick_arrival` reports CV ticks as
/// late. When `inOutputTime`'s host time is not flagged valid,
/// `inNow.hostTime` stands in for V(k). When `inNow`'s own host time is not
/// flagged valid, its field is not read (it can hold 0, which maps to the
/// machine's boot): the callback is running now, so the current host time
/// (`host_now_ns`) stands in for it. The period is `inOutputTime`'s
/// `videoRefreshPeriod / videoTimeScale` when flagged valid, else `inNow`'s
/// when flagged valid, else `native_fallback`, the link's nominal period.
pub(crate) fn tick_from_cv(
    clock: &HostClock,
    now: &CvTimeStamp,
    output: &CvTimeStamp,
    native_fallback: Duration,
) -> LinkTick {
    let period = stamp_period(now, output).unwrap_or(native_fallback);
    let now_ns = host_time_ns(now).unwrap_or_else(host_now_ns);
    tick_on_output_grid(
        clock,
        now_ns,
        host_time_ns(output),
        frames_ahead(now, output),
        period,
    )
}

/// What one link's callback reads: allocated once per link, never freed.
struct SourceContext {
    state: Mutex<CallbackState>,
    /// Whether CoreVideo refused the link's last start.
    ///
    /// Outside the mutex: the thread that starts the link writes it and
    /// the registry reads it, and neither waits for a callback. A callback
    /// never touches it.
    start_failed: AtomicBool,
}

/// The running registrations' sinks, the host clock, and the link's
/// nominal period.
struct CallbackState {
    sinks: Vec<Arc<dyn LinkSink>>,
    clock: HostClock,
    /// The display's nominal period: the fallback for a callback whose
    /// stamps carry none. It is re-read whenever the link is pointed at a
    /// display, and every callback with a stamp flagged
    /// `kCVTimeStampVideoRefreshPeriodValid` replaces it, so a mode change
    /// on the same display (which keeps its id, so nothing re-points the
    /// link) does not leave it stale. An unflagged stamp never replaces
    /// it, whatever its fields hold.
    nominal: Option<Duration>,
    /// What the hardware tests read back.
    #[cfg(test)]
    seen: Seen,
}

/// A link's callbacks so far, for the hardware tests.
#[cfg(test)]
#[derive(Default)]
struct Seen {
    /// Every callback CoreVideo made, ticking or not.
    callbacks: usize,
    /// The stamps of the first [`Seen::KEPT`] callbacks that ticked a sink.
    stamps: Vec<(CvTimeStamp, CvTimeStamp)>,
}

#[cfg(test)]
impl Seen {
    const KEPT: usize = 256;
}

impl SourceContext {
    fn new() -> Self {
        Self {
            state: Mutex::new(CallbackState {
                sinks: Vec::new(),
                clock: HostClock::sample(),
                nominal: None,
                #[cfg(test)]
                seen: Seen::default(),
            }),
            start_failed: AtomicBool::new(false),
        }
    }

    /// Record whether CoreVideo refused the link's start just made.
    fn set_start_failed(&self, failed: bool) {
        self.start_failed.store(failed, Ordering::Relaxed);
    }

    /// Whether CoreVideo refused the link's last start, read once: the
    /// record is cleared.
    fn take_start_failed(&self) -> bool {
        self.start_failed.swap(false, Ordering::Relaxed)
    }

    /// Record the nominal period of the display the link now points at.
    fn set_nominal(&self, nominal: Option<Duration>) {
        lock(&self.state).nominal = nominal;
    }

    /// The recorded nominal period.
    #[cfg(test)]
    fn nominal(&self) -> Option<Duration> {
        lock(&self.state).nominal
    }

    /// Callbacks made so far, ticking or not.
    #[cfg(test)]
    fn callbacks(&self) -> usize {
        lock(&self.state).seen.callbacks
    }

    /// The stamps of the first callbacks that ticked a sink.
    #[cfg(test)]
    fn stamps(&self) -> Vec<(CvTimeStamp, CvTimeStamp)> {
        lock(&self.state).seen.stamps.clone()
    }

    /// Replace the sinks the callback ticks.
    ///
    /// The old list is dropped after the lock is released.
    fn publish(&self, sinks: Vec<Arc<dyn LinkSink>>) {
        let replaced = std::mem::replace(&mut lock(&self.state).sinks, sinks);
        drop(replaced);
    }

    /// One CoreVideo callback: tick every running sink.
    ///
    /// The lock is held while the sinks tick, so a registration that
    /// `publish` removed gets no later tick (`VsyncSource::stop`). A sink
    /// only records and notifies (`LinkSink`), and nothing waits on a
    /// callback while it holds this lock, so holding it cannot deadlock.
    fn on_callback(&self, now: &CvTimeStamp, output: &CvTimeStamp) {
        let mut state = lock(&self.state);
        #[cfg(test)]
        {
            state.seen.callbacks += 1;
        }
        if state.sinks.is_empty() {
            return;
        }
        #[cfg(test)]
        if state.seen.stamps.len() < Seen::KEPT {
            state.seen.stamps.push((*now, *output));
        }
        if state.clock.is_stale(Instant::now()) {
            state.clock = HostClock::sample();
        }
        // The stamps name the current mode's period: keep the fallback on it.
        // Only a stamp flagged valid counts (`stamp_period`), so stale fields
        // in an unflagged one never persist into later fallback ticks. A
        // parked link's late callback can carry the old display's once; the
        // next callback carries the new one's.
        if let Some(period) = stamp_period(now, output) {
            state.nominal = Some(period);
        }
        let tick = tick_from_cv(
            &state.clock,
            now,
            output,
            state.nominal.unwrap_or(DEFAULT_PERIOD),
        );
        for sink in &state.sinks {
            sink.tick(tick);
        }
    }

    /// Tick every running sink with `tick`, as a callback would.
    #[cfg(test)]
    fn deliver(&self, tick: LinkTick) {
        let state = lock(&self.state);
        for sink in &state.sinks {
            sink.tick(tick);
        }
    }
}

#[allow(clippy::cast_ptr_alignment)]
unsafe extern "C" fn output_callback(
    _link: CvDisplayLinkRef,
    now: *const CvTimeStamp,
    output: *const CvTimeStamp,
    _flags_in: u64,
    _flags_out: *mut u64,
    context: *mut c_void,
) -> CvReturn {
    // SAFETY: `context` is the `SourceContext` the registry installed with
    // this link. Contexts are never freed, so it is valid on every callback,
    // however late: after the link was stopped, parked or pointed at another
    // display.
    let context = unsafe { &*context.cast::<SourceContext>() };
    // SAFETY: CoreVideo passes valid timestamps for the call's duration.
    let Some(now) = (unsafe { now.as_ref() }) else {
        return CV_RETURN_SUCCESS;
    };
    // SAFETY: as above.
    let Some(output) = (unsafe { output.as_ref() }) else {
        return CV_RETURN_SUCCESS;
    };
    context.on_callback(now, output);
    CV_RETURN_SUCCESS
}

/// A CVDisplayLinkRef the registry keeps for the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CvLinkPtr(CvDisplayLinkRef);

// SAFETY: a CVDisplayLinkRef is a CoreFoundation object that may be
// started, stopped and pointed at a display from any thread, one call at a
// time (`LINK_CALLS`); this module never dereferences it.
unsafe impl Send for CvLinkPtr {}
// SAFETY: as above.
unsafe impl Sync for CvLinkPtr {}

/// The CoreVideo calls the registry makes; tests substitute a fake.
trait CvBackend: Send + Sync {
    /// A new, stopped link for `display_id` (`0`: every active display)
    /// whose callback reads `context`, and the nominal refresh period of
    /// the display it is on, when CoreVideo knows it.
    ///
    /// No other thread can reach the link until this returns, so making it
    /// waits for no call on another link.
    fn create(
        &self,
        display_id: u32,
        context: &'static SourceContext,
    ) -> Result<(CvLinkPtr, Option<Duration>), LinkError>;
    /// Point a parked link at `display_id`.
    ///
    /// A link that refuses the display stays on the one it had.
    fn set_display(&self, link: CvLinkPtr, display_id: u32) -> Result<(), LinkError>;
    /// Start the link's callbacks, and record in `context`, the link's
    /// own, whether the start took ([`SourceContext::set_start_failed`]).
    ///
    /// CoreVideo can hold the caller of this and of [`CvBackend::stop`], so
    /// the registry makes both calls through its [`CvControl`], in the
    /// order of the states they follow, and waits for neither.
    fn start(&self, link: CvLinkPtr, context: &SourceContext);
    /// Stop the link's callbacks; see [`CvBackend::start`].
    fn stop(&self, link: CvLinkPtr);
    /// The nominal refresh period of the display a parked link is now on,
    /// when CoreVideo knows it.
    fn nominal_period(&self, link: CvLinkPtr) -> Option<Duration>;
}

/// Held for each CoreVideo call on a link that another thread can reach.
///
/// CVDisplayLink.h marks `CVDisplayLinkRef` non-sendable
/// (`CV_SWIFT_NONSENDABLE`), so this module never makes two calls on one
/// link at once. Starts and stops run on the control thread, outside the
/// registry lock, while the registry points a parked link at a display or
/// reads its nominal period: this lock keeps those apart. A link that
/// [`CvBackend::create`] has not returned yet is reachable by no other
/// thread, and is made and read without it.
///
/// A registry call can therefore wait for a start or stop in progress, and
/// a stop can take most of a display period (`CoreVideo::stop`). Only a
/// call that gives a display its first source waits, and only when a link
/// is parked: it tries the parked links, and reads the period of the one it
/// takes, under this lock. It waits with the registry locked. The
/// `kui-link` thread never takes this lock, but it starts, stops and drops
/// CV registrations through the registry, so one of those made meanwhile
/// waits as long, and every window's armed deadline with it. Callbacks
/// never take it.
///
/// It is one lock for all the links, so a call on one link waits for a
/// call in progress on another too. Starts and stops wait for one another
/// in any case, whatever their links: the control thread makes them one at
/// a time, so a start for one display's link is made after a stop in
/// progress on another's ([`CvControl::global`]).
static LINK_CALLS: Mutex<()> = Mutex::new(());

/// The real backend.
struct CoreVideo;

impl CoreVideo {
    /// A new link with no callback, pointed at `display_id` (`0`: left on
    /// the main display).
    ///
    /// Every link is made for all the active displays
    /// (`CVDisplayLinkCreateWithActiveCGDisplays`) and then pointed at its
    /// own, as GPUI does, so a parked link can later be pointed at any
    /// display that was active when it was made. CVDisplayLink.h describes
    /// a link by the displays it was created for, and says nothing of
    /// pointing a single-display link
    /// (`CVDisplayLinkCreateWithCGDisplay`) at another display. A display
    /// that the all-displays link will not take gets a single-display link,
    /// so nothing that call can serve fails here. CoreVideo refuses an id
    /// it does not know with `kCVReturnInvalidDisplay`, -6670, from both
    /// calls (measured on macOS 27).
    fn new_link(display_id: u32) -> Result<CvDisplayLinkRef, LinkError> {
        let mut link: CvDisplayLinkRef = std::ptr::null_mut();
        // SAFETY: `link` is a valid out-pointer.
        let status = unsafe { CVDisplayLinkCreateWithActiveCGDisplays(&raw mut link) };
        if status == CV_RETURN_SUCCESS && !link.is_null() {
            if display_id == 0 {
                return Ok(link);
            }
            // SAFETY: a valid link, just created.
            let pointed = unsafe { CVDisplayLinkSetCurrentCGDisplay(link, display_id) };
            if pointed == CV_RETURN_SUCCESS {
                return Ok(link);
            }
            // SAFETY: no callback was installed, so CoreVideo never calls
            // into this link: release the reference this call owns.
            unsafe { CVDisplayLinkRelease(link) };
        } else if display_id == 0 {
            return Err(LinkError::CreateFailed(status));
        }
        let mut link: CvDisplayLinkRef = std::ptr::null_mut();
        // SAFETY: `link` is a valid out-pointer.
        let status = unsafe { CVDisplayLinkCreateWithCGDisplay(display_id, &raw mut link) };
        if status != CV_RETURN_SUCCESS || link.is_null() {
            return Err(LinkError::CreateFailed(status));
        }
        Ok(link)
    }

    /// `link`'s nominal refresh period, when CoreVideo knows it.
    ///
    /// The caller keeps every other call off `link` meanwhile: it holds
    /// [`LINK_CALLS`], or no other thread can reach the link yet.
    fn read_nominal(link: CvLinkPtr) -> Option<Duration> {
        // SAFETY: a valid link, never released; the call only reads it.
        let time = unsafe { CVDisplayLinkGetNominalOutputVideoRefreshPeriod(link.0) };
        cv_time_period(time)
    }
}

impl CvBackend for CoreVideo {
    fn create(
        &self,
        display_id: u32,
        context: &'static SourceContext,
    ) -> Result<(CvLinkPtr, Option<Duration>), LinkError> {
        let link = Self::new_link(display_id)?;
        let context = std::ptr::from_ref(context).cast_mut().cast();
        // SAFETY: `link` was just created, and `context` lives for the
        // process, so the callback may read it at any time.
        let status = unsafe { CVDisplayLinkSetOutputCallback(link, output_callback, context) };
        if status != CV_RETURN_SUCCESS {
            // SAFETY: no callback was installed, so CoreVideo never calls
            // into this link: release the reference this call owns.
            unsafe { CVDisplayLinkRelease(link) };
            return Err(LinkError::CreateFailed(status));
        }
        let link = CvLinkPtr(link);
        // The registry has not seen the link yet, so no start or stop of it
        // can be in progress: the read takes no `LINK_CALLS`.
        Ok((link, Self::read_nominal(link)))
    }

    fn set_display(&self, link: CvLinkPtr, display_id: u32) -> Result<(), LinkError> {
        let _calls = lock(&LINK_CALLS);
        // SAFETY: a valid link, never released. CVDisplayLink.h allows this
        // even on a running link.
        let status = unsafe { CVDisplayLinkSetCurrentCGDisplay(link.0, display_id) };
        if status == CV_RETURN_SUCCESS {
            Ok(())
        } else {
            Err(LinkError::CreateFailed(status))
        }
    }

    /// `CVDisplayLinkStart`.
    ///
    /// A running link reports `kCVReturnDisplayLinkAlreadyRunning` (-6671,
    /// measured), which is what was asked for. Any other failure leaves
    /// the link stopped: its windows get no ticks and their
    /// FrameSchedulers pace from their last period. It is recorded in
    /// `context` (kui-frame has nowhere to log it), and the registry asks
    /// for the start again the next time it syncs that display's link
    /// while a registration on it runs ([`CvRegistry::request`]): when
    /// another registration on the display starts, stops or leaves, when
    /// one is retargeted onto or off it, or when the window's own link is
    /// stopped and started (the host stops an occluded window's). No timer
    /// retries it.
    fn start(&self, link: CvLinkPtr, context: &SourceContext) {
        let status = {
            let _calls = lock(&LINK_CALLS);
            // SAFETY: a valid link with its callback installed, started
            // from outside the callback, as CVDisplayLink.h requires.
            unsafe { CVDisplayLinkStart(link.0) }
        };
        context.set_start_failed(
            status != CV_RETURN_SUCCESS && status != CV_RETURN_DISPLAY_LINK_ALREADY_RUNNING,
        );
    }

    /// `CVDisplayLinkStop`.
    ///
    /// It can hold its caller until the display link's own thread next
    /// wakes (measured on macOS 27 at 120 Hz, under load: up to 7.4 ms, and
    /// over 1 ms for up to 1 stop in 20), which is why the registry makes
    /// this call on its control thread ([`CvControl`]), and a caller of the
    /// registry waits for it only where [`LINK_CALLS`] says.
    fn stop(&self, link: CvLinkPtr) {
        let _calls = lock(&LINK_CALLS);
        // SAFETY: a valid link; stopping a stopped link is harmless
        // (`kCVReturnDisplayLinkNotRunning`, -6672, measured).
        unsafe { CVDisplayLinkStop(link.0) };
    }

    fn nominal_period(&self, link: CvLinkPtr) -> Option<Duration> {
        let _calls = lock(&LINK_CALLS);
        Self::read_nominal(link)
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// Where a registry makes its backend's start and stop calls.
enum CvControl {
    /// The `kui-cv-ctl` thread, which runs the jobs posted to it in order.
    Thread(mpsc::Sender<Job>),
    /// The caller's own thread, for tests of the registry's bookkeeping
    /// over a fake backend whose calls return at once.
    #[cfg(test)]
    Inline,
}

impl CvControl {
    /// The process's `kui-cv-ctl` thread, spawned on first use: when the
    /// first registry is made, so a process that never registers on a
    /// CVDisplayLink never has it.
    ///
    /// CoreVideo's start and stop get a thread of their own because a stop
    /// can block for most of a display period (`CoreVideo::stop`). On the
    /// link run loop it would delay every tick that the view links deliver
    /// there, and on the registry's caller it would hold the link thread,
    /// with its own registry locked, or the main thread. The thread runs at
    /// user-interactive QoS, since a start gates a window's first tick.
    /// With nothing posted it sleeps in the channel's receive and takes no
    /// wakes. It lives for the process, as the `kui-link` and `kui-link-rl`
    /// threads do: the sender is kept here, so the channel never closes,
    /// and nothing joins the thread.
    ///
    /// It is one thread for every link, and it makes one call at a time, in
    /// the order asked for. A start or stop asked for while a stop is in
    /// progress is therefore made after it, on another display's link as
    /// on the same one: up to about one period later, of the display whose
    /// link is stopping (`CoreVideo::stop`). The caller of the registry
    /// has returned by then; the call is what waits. A window whose link's
    /// start waits gets no tick until the start is made, and its
    /// FrameScheduler paces it from its extrapolated grid meanwhile. A link
    /// whose stop waits goes on calling back for as long, with no sink to
    /// tick. This fallback source accepts both delays in exchange for one
    /// queue that keeps every link's calls in the order asked for.
    fn global() -> &'static Self {
        static GLOBAL: OnceLock<CvControl> = OnceLock::new();
        GLOBAL.get_or_init(Self::spawn_thread)
    }

    fn spawn_thread() -> Self {
        let (jobs, posted) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("kui-cv-ctl".to_owned())
            .spawn(move || {
                // The `kui-link` thread's policy (`link_thread` module doc):
                // a panic here would otherwise drop every later start and
                // stop in silence.
                let _abort = AbortOnPanic;
                // ADR-047 rule 6; a failure keeps the default QoS, which
                // the control thread's test catches.
                let _ = crate::qos::set_current_thread_user_interactive();
                for job in posted {
                    // As the link run loop runs its jobs: this thread has
                    // no autorelease pool of its own for whatever CoreVideo
                    // autoreleases on its caller.
                    objc2_06::rc::autoreleasepool(|_| job());
                }
            })
            .expect("spawn the kui-cv-ctl thread");
        Self::Thread(jobs)
    }

    /// Run `job` after every job posted earlier, without waiting for it.
    fn post(&self, job: impl FnOnce() + Send + 'static) {
        match self {
            Self::Thread(jobs) => {
                // The thread never ends (a job that panics aborts the
                // process), so there is always a receiver.
                let _ = jobs.send(Box::new(job));
            }
            #[cfg(test)]
            Self::Inline => job(),
        }
    }
}

/// The most links a registry ever holds, in use and parked together.
///
/// Links are never released (module doc), so this is what bounds them in a
/// process that keeps meeting displays its parked links refuse. It is far
/// above the displays a Mac drives at once. A creation past it fails as any
/// other failed creation does, and the links already made keep serving
/// their displays.
const MAX_LINKS: usize = 16;

/// A link and the context its callback reads, both kept for the process.
#[derive(Clone, Copy)]
struct PooledLink {
    link: CvLinkPtr,
    context: &'static SourceContext,
}

/// One window's registration.
struct Registration {
    id: u64,
    sink: Arc<dyn LinkSink>,
    running: bool,
}

/// A display's shared link and the windows registered on it.
struct DisplaySource {
    display_id: u32,
    pooled: PooledLink,
    windows: Vec<Registration>,
    /// Whether the link was last asked to start.
    started: bool,
}

#[derive(Default)]
struct RegistryState {
    next_id: u64,
    /// Displays with at least one registration.
    displays: Vec<DisplaySource>,
    /// Stopped links with no registration, reused before a new link.
    parked: Vec<PooledLink>,
    /// A context whose link creation failed, reused by the next attempt.
    spare: Option<&'static SourceContext>,
    /// Contexts ever allocated; the tests check the bound.
    #[cfg(test)]
    contexts_allocated: usize,
}

impl RegistryState {
    /// The display index and window index of registration `id`.
    fn find(&self, id: u64) -> Option<(usize, usize)> {
        self.displays
            .iter()
            .enumerate()
            .find_map(|(display, source)| {
                source
                    .windows
                    .iter()
                    .position(|window| window.id == id)
                    .map(|window| (display, window))
            })
    }
}

/// The process's shared CVDisplayLinks: one per display with a CV window.
///
/// Callbacks never take its lock; each takes only its own context's.
struct CvRegistry {
    backend: Arc<dyn CvBackend>,
    /// Where the backend's start and stop calls are made.
    control: &'static CvControl,
    state: Mutex<RegistryState>,
}

impl CvRegistry {
    /// The registry over CoreVideo, created on first use.
    fn global() -> &'static Self {
        static GLOBAL: OnceLock<CvRegistry> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::new(Arc::new(CoreVideo)))
    }

    /// A registry that starts and stops `backend`'s links on the control
    /// thread ([`CvControl::global`]).
    fn new(backend: Arc<dyn CvBackend>) -> Self {
        Self::with_control(backend, CvControl::global())
    }

    fn with_control(backend: Arc<dyn CvBackend>, control: &'static CvControl) -> Self {
        Self {
            backend,
            control,
            state: Mutex::new(RegistryState::default()),
        }
    }

    /// Register a stopped `sink` on `display_id`'s link; returns its id.
    fn register(&self, display_id: u32, sink: Arc<dyn LinkSink>) -> Result<u64, LinkError> {
        let mut state = lock(&self.state);
        let display = self.display_index(&mut state, display_id)?;
        let id = state.next_id;
        state.next_id += 1;
        state.displays[display].windows.push(Registration {
            id,
            sink,
            running: false,
        });
        Ok(id)
    }

    /// Run or pause registration `id`.
    fn set_running(&self, id: u64, running: bool) {
        let mut state = lock(&self.state);
        let Some((display, window)) = state.find(id) else {
            return;
        };
        let source = &mut state.displays[display];
        source.windows[window].running = running;
        self.sync(source);
    }

    /// Remove registration `id`.
    ///
    /// Returns its sink, for the caller to drop after the lock is released.
    fn unregister(&self, id: u64) -> Option<Arc<dyn LinkSink>> {
        let mut state = lock(&self.state);
        let (display, window) = state.find(id)?;
        let registration = state.displays[display].windows.remove(window);
        self.sync(&mut state.displays[display]);
        Self::park_if_empty(&mut state, display);
        Some(registration.sink)
    }

    /// Move registration `id` to `display_id`'s link, keeping its running
    /// state. A no-op for the display it is on, or an unknown id.
    ///
    /// Break before make. The old link's callback loses the sink, which
    /// waits for a tick in flight, before the new link's callback gains it
    /// and before the new link is asked to start. A sink is therefore never
    /// on two links at once, whose two grids would re-anchor its window's
    /// FrameScheduler on alternate ticks. Ticks pause instead, until the
    /// new link's first callback, and the scheduler paces from the old
    /// grid, extrapolated, meanwhile. The new link's start is requested
    /// before the old link's stop, so it never waits behind that stop
    /// (`CoreVideo::stop`).
    ///
    /// That first callback comes only once a start of the new link takes.
    /// The start is made after this returns, and one that CoreVideo
    /// refuses is only recorded (`CoreVideo::start`). The scheduler then
    /// goes on pacing from the old grid, so no demand is lost, until a
    /// later start takes: one is asked for at the next sync of that link
    /// while a registration on it runs ([`Self::request`]).
    fn retarget(&self, id: u64, display_id: u32) -> Result<(), LinkError> {
        let mut state = lock(&self.state);
        let Some((from, window)) = state.find(id) else {
            return Ok(());
        };
        if state.displays[from].display_id == display_id {
            return Ok(());
        }
        // Only appends, so `from` stays valid.
        let to = self.display_index(&mut state, display_id)?;
        let registration = state.displays[from].windows.remove(window);
        let from_runs = Self::publish(&state.displays[from]);
        state.displays[to].windows.push(registration);
        self.sync(&mut state.displays[to]);
        self.request(&mut state.displays[from], from_runs);
        Self::park_if_empty(&mut state, from);
        Ok(())
    }

    /// The index of `display_id`'s source, making one if it has none.
    ///
    /// A parked link pointed at the display comes first ([`Self::reuse_parked`]),
    /// then a new link, so the call fails only when no parked link takes
    /// the display and none can be made: CoreVideo refuses, or the registry
    /// already holds [`MAX_LINKS`] (`kCVReturnAllocationFailed`, with no
    /// link and no context made). A parked link that CoreVideo was still
    /// calling back when it was stopped can, once, tick its new windows
    /// with the old display's stamps; the next tick carries the new
    /// display's.
    fn display_index(
        &self,
        state: &mut RegistryState,
        display_id: u32,
    ) -> Result<usize, LinkError> {
        if let Some(index) = state
            .displays
            .iter()
            .position(|source| source.display_id == display_id)
        {
            return Ok(index);
        }
        let (pooled, nominal) = if let Some(parked) = self.reuse_parked(state, display_id) {
            // The link may now serve a display with another rate: re-read
            // its nominal period.
            (parked, self.backend.nominal_period(parked.link))
        } else {
            // Every link the registry holds is in use or parked, and the
            // parked ones all refused this display.
            if state.displays.len() + state.parked.len() >= MAX_LINKS {
                return Err(LinkError::CreateFailed(CV_RETURN_ALLOCATION_FAILED));
            }
            let context = Self::take_context(state);
            match self.backend.create(display_id, context) {
                Ok((link, nominal)) => (PooledLink { link, context }, nominal),
                Err(error) => {
                    state.spare = Some(context);
                    return Err(error);
                }
            }
        };
        // The nominal period is the fallback for a callback whose stamps
        // carry none. The context lock is taken under the registry lock,
        // the same order as `sync`, and callbacks never take the registry
        // lock. A mode change on a display keeps its id and never reaches
        // here: the callback refreshes the fallback from its stamps
        // instead.
        pooled.context.set_nominal(nominal);
        state.displays.push(DisplaySource {
            display_id,
            pooled,
            windows: Vec::new(),
            started: false,
        });
        Ok(state.displays.len() - 1)
    }

    /// Take a parked link for `display_id`, pointed at it.
    ///
    /// The link parked last is tried first, then the ones before it. A link
    /// that CoreVideo will not point at the display (it serves only the
    /// displays that were active when it was made) stays parked for a
    /// display it can serve, so displays whose links refuse each other
    /// still share one link each. `0` (every active display) takes the link
    /// parked last and leaves it on the display it last served.
    fn reuse_parked(&self, state: &mut RegistryState, display_id: u32) -> Option<PooledLink> {
        if display_id == 0 {
            return state.parked.pop();
        }
        let index = state
            .parked
            .iter()
            .rposition(|parked| self.backend.set_display(parked.link, display_id).is_ok())?;
        Some(state.parked.remove(index))
    }

    /// The spare context, or a new one leaked for the process.
    fn take_context(state: &mut RegistryState) -> &'static SourceContext {
        if let Some(context) = state.spare.take() {
            return context;
        }
        #[cfg(test)]
        {
            state.contexts_allocated += 1;
        }
        Box::leak(Box::new(SourceContext::new()))
    }

    /// Publish `source`'s running sinks, then ask for its link to start or
    /// stop.
    ///
    /// Publishing is what stops the ticks: it returns once no callback is
    /// ticking a removed sink. The start or stop itself is only posted
    /// here ([`CvControl::post`]), under the registry lock, so the calls
    /// reach CoreVideo in the order of the states they follow, and no
    /// caller (the link thread, with its own registry locked, or the main
    /// thread) waits for CoreVideo here. A link asked to stop can be parked
    /// and pointed at another display before it has stopped, which
    /// CVDisplayLink.h allows; the backend keeps the two calls apart.
    fn sync(&self, source: &mut DisplaySource) {
        let run = Self::publish(source);
        self.request(source, run);
    }

    /// Hand `source`'s running sinks to its link's callback, and return
    /// whether any registration on it runs.
    fn publish(source: &DisplaySource) -> bool {
        let running: Vec<Arc<dyn LinkSink>> = source
            .windows
            .iter()
            .filter(|window| window.running)
            .map(|window| Arc::clone(&window.sink))
            .collect();
        let run = !running.is_empty();
        source.pooled.context.publish(running);
        run
    }

    /// Ask for `source`'s link to start (`run`) or stop, unless that is
    /// the state it was last asked for.
    ///
    /// A start that CoreVideo refused is the exception: the link was asked
    /// to start and is not running, so while a registration on it runs the
    /// start is asked for again, once per call. The record of the refusal
    /// is cleared here whatever `run` is, so a stop leaves nothing of it
    /// for the link's next run. The record can be stale, because starts
    /// are made after they are asked for: one written after its link was
    /// parked and reused costs that link one start request more, which a
    /// running link answers with `kCVReturnDisplayLinkAlreadyRunning`, and
    /// never one less.
    fn request(&self, source: &mut DisplaySource, run: bool) {
        let refused = source.pooled.context.take_start_failed();
        if run != source.started || (run && refused) {
            source.started = run;
            let backend = Arc::clone(&self.backend);
            let PooledLink { link, context } = source.pooled;
            if run {
                self.control.post(move || backend.start(link, context));
            } else {
                self.control.post(move || backend.stop(link));
            }
        }
    }

    /// Park `display`'s link, which `sync` has asked to stop, once no
    /// registration is left on it.
    fn park_if_empty(state: &mut RegistryState, display: usize) {
        if state.displays[display].windows.is_empty() {
            let source = state.displays.swap_remove(display);
            state.parked.push(source.pooled);
        }
    }

    /// The context of the link that registration `id` is on.
    #[cfg(test)]
    fn context_of(&self, id: u64) -> Option<&'static SourceContext> {
        let state = lock(&self.state);
        let (display, _) = state.find(id)?;
        Some(state.displays[display].pooled.context)
    }

    /// The link that registration `id` is on.
    #[cfg(test)]
    fn link_of(&self, id: u64) -> Option<CvLinkPtr> {
        let state = lock(&self.state);
        let (display, _) = state.find(id)?;
        Some(state.displays[display].pooled.link)
    }

    /// Contexts ever allocated.
    #[cfg(test)]
    fn contexts_allocated(&self) -> usize {
        lock(&self.state).contexts_allocated
    }

    /// (Displays with a link, parked links.)
    #[cfg(test)]
    fn sources(&self) -> (usize, usize) {
        let state = lock(&self.state);
        (state.displays.len(), state.parked.len())
    }
}

/// One window's registration on its display's shared CVDisplayLink.
///
/// Stopped until [`VsyncSource::start`]. Dropping it removes the
/// registration and frees the window's sink; the display's link stops when
/// no registration on it runs.
pub struct CvDisplayLink {
    registry: &'static CvRegistry,
    id: u64,
    control: RunState,
}

impl std::fmt::Debug for CvDisplayLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CvDisplayLink")
            .field("id", &self.id)
            .field("control", &self.control)
            .finish_non_exhaustive()
    }
}

impl CvDisplayLink {
    /// Register `sink` on the shared link for `display_id` (a `CGDirectDisplayID`).
    ///
    /// Fails with the CVReturn status when the display has no link yet, no
    /// parked link can be pointed at it and none can be made. That includes
    /// a process that already holds its 16 links, in use and parked, none
    /// of which takes this display: `kCVReturnAllocationFailed` (-6662).
    ///
    /// `0` means every active display: a link that is on no display in
    /// particular. A new one starts on the main display, and a parked one
    /// stays on the display it last served, so a window registered with `0`
    /// can tick at another display's rate until it is retargeted
    /// ([`CvRetarget`]). `0` is also a source of its own, apart from the
    /// main display's id, so the two can hold a link each.
    pub fn new(display_id: u32, sink: Arc<dyn LinkSink>) -> Result<Self, LinkError> {
        Self::register(CvRegistry::global(), display_id, sink)
    }

    fn register(
        registry: &'static CvRegistry,
        display_id: u32,
        sink: Arc<dyn LinkSink>,
    ) -> Result<Self, LinkError> {
        let id = registry.register(display_id, sink)?;
        Ok(Self {
            registry,
            id,
            control: RunState::default(),
        })
    }

    /// A handle that moves this registration to another display.
    pub fn retarget_handle(&self) -> CvRetarget {
        CvRetarget {
            registry: self.registry,
            id: self.id,
        }
    }
}

impl VsyncSource for CvDisplayLink {
    fn start(&mut self) {
        if self.control.request(true).is_some() {
            self.registry.set_running(self.id, true);
        }
    }

    fn stop(&mut self) {
        if self.control.request(false).is_some() {
            self.registry.set_running(self.id, false);
        }
    }

    fn is_running(&self) -> bool {
        self.control.is_running()
    }

    fn kind(&self) -> VsyncKind {
        VsyncKind::CvDisplayLink
    }
}

impl Drop for CvDisplayLink {
    fn drop(&mut self) {
        // The sink drops here, after the registry lock is released.
        let sink = self.registry.unregister(self.id);
        drop(sink);
    }
}

/// Moves one window's CV registration between displays.
///
/// `Send + Sync` and cheap to clone. The host keeps one per CV-driven
/// window, beside the window, and calls [`CvRetarget::retarget`] when the
/// window changes display.
#[derive(Clone)]
pub struct CvRetarget {
    registry: &'static CvRegistry,
    id: u64,
}

impl std::fmt::Debug for CvRetarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CvRetarget")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

// The host calls a `CvRetarget` on the main thread while the link thread
// drives the registration, so it must stay `Send + Sync` whatever fields it
// gains.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CvRetarget>();
};

impl CvRetarget {
    /// Move the registration to `display_id`'s shared link.
    ///
    /// Its running state moves with it: the old display's link stops if no
    /// other registration on it runs, and the new one starts if this one
    /// runs.
    ///
    /// The move breaks before it makes. The old link's sink is removed,
    /// which waits for a tick in flight, before the new link can reach the
    /// sink and before that link is asked to start. The two links
    /// therefore never tick one sink at once: the window's FrameScheduler
    /// re-anchors on the grid of every tick it accepts
    /// (`FrameScheduler::observe` with `SchedulerEvent::Link`), so two
    /// grids would re-anchor it on alternate ticks, its period and budgets
    /// flipping between the two displays'. Ticks pause instead, from this
    /// call until the new link's first callback: its next vsync when the
    /// link already runs for another window, later when it had to start.
    /// The scheduler paces the window from the old grid, extrapolated,
    /// meanwhile, so no demand is lost, and re-anchors from the new link's
    /// next accepted tick, which carries that display's timestamp and
    /// period.
    ///
    /// That tick comes only once a start of the new link takes. The start
    /// is made after this call has returned, so a start that CoreVideo
    /// refuses is not reported here: the call still returns `Ok`, and no
    /// callback follows. The scheduler goes on pacing the window from the
    /// old grid, so no demand is lost, until a later start takes. One is
    /// asked for when another registration on that display starts, stops
    /// or leaves, when one is retargeted onto or off it, or when this
    /// window's own source is stopped and started. No timer asks.
    ///
    /// A no-op for the display it is on, and after the registration was
    /// dropped. Fails, leaving the registration where it was, when the
    /// display has no link and none can be made.
    pub fn retarget(&self, display_id: u32) -> Result<(), LinkError> {
        self.registry.retarget(self.id, display_id)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
    use std::time::{Duration, Instant};

    use super::{
        CV_HOST_TIME_VALID, CV_REFRESH_PERIOD_VALID, CV_RETURN_ALLOCATION_FAILED,
        CV_TIME_IS_INDEFINITE, CV_VIDEO_TIME_VALID, CoreVideo, CvBackend, CvControl, CvDisplayLink,
        CvLinkPtr, CvRegistry, CvSmpteTime, CvTime, CvTimeStamp, MAX_LINKS, SNAP_TOLERANCE_NS,
        SourceContext, cv_time_period, frame_vsync_ns, frames_ahead, host_time_ns, latest_vsync_ns,
        refresh_period, stamp_period, tick_from_cv, tick_on_output_grid,
    };
    use crate::link_thread::LinkRunLoop;
    use crate::vsync::macos::host_time::{HostClock, mach_ticks_to_host_ns};
    use crate::vsync::{DEFAULT_PERIOD, LinkError};
    use crate::{
        ControlFlow, Decision, FrameScheduler, LATCH_RESERVE, LinkSink, LinkTick, SchedulerConfig,
        SchedulerEvent, StageBudgets, VsyncKind, VsyncSource,
    };

    #[derive(Default)]
    struct RecordingSink {
        ticks: Mutex<Vec<LinkTick>>,
        arrived: Condvar,
    }

    impl LinkSink for RecordingSink {
        fn tick(&self, tick: LinkTick) {
            self.ticks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(tick);
            self.arrived.notify_all();
        }
    }

    impl RecordingSink {
        fn wait_for(&self, count: usize, timeout: Duration) -> Vec<LinkTick> {
            let guard = self.ticks.lock().unwrap_or_else(PoisonError::into_inner);
            let (guard, _) = self
                .arrived
                .wait_timeout_while(guard, timeout, |ticks| ticks.len() < count)
                .unwrap_or_else(PoisonError::into_inner);
            guard.clone()
        }

        fn ticks(&self) -> Vec<LinkTick> {
            self.ticks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    /// A recording sink, and the same sink as the `dyn LinkSink` a link takes.
    fn recording() -> (Arc<RecordingSink>, Arc<dyn LinkSink>) {
        let sink = Arc::new(RecordingSink::default());
        let dyn_sink: Arc<dyn LinkSink> = sink.clone();
        (sink, dyn_sink)
    }

    /// 120 Hz in CoreVideo's units: 1 000 000 / 120 000 000 s.
    const PERIOD_120_HZ_NS: u64 = 8_333_333;
    /// 60 Hz.
    const PERIOD_60_HZ: Duration = Duration::from_nanos(16_666_667);
    /// 240 Hz.
    const PERIOD_240_HZ: Duration = Duration::from_nanos(4_166_667);
    /// The period a display link measured on the owner's 75 Hz display.
    const PERIOD_75_HZ_LINK: Duration = Duration::from_nanos(13_338_208);
    /// The output time (host ns) of the snapping tests.
    const OUTPUT_NS: u64 = 100_000_000;

    fn tick_at(timestamp: Instant, period: Duration) -> LinkTick {
        LinkTick {
            timestamp,
            target: timestamp + period,
            period,
            native_period: period,
        }
    }

    #[test]
    fn the_timestamp_layout_matches_corevideo() {
        assert_eq!(std::mem::size_of::<CvSmpteTime>(), 24);
        assert_eq!(std::mem::size_of::<CvTimeStamp>(), 80);
        assert_eq!(std::mem::size_of::<CvTime>(), 16);
    }

    #[test]
    fn invalid_output_flags_fall_back_to_the_callback_time() {
        let base = Instant::now();
        let clock = HostClock::from_pair(base, mach_ticks_to_host_ns(1_000_000));
        // `inNow`'s host time and period are flagged valid, so the tick
        // takes both.
        let now = CvTimeStamp {
            host_time: 1_000_000,
            video_time_scale: 120_000_000,
            video_refresh_period: 1_000_000,
            flags: CV_HOST_TIME_VALID | CV_REFRESH_PERIOD_VALID,
            ..CvTimeStamp::default()
        };
        // An output time without `kCVTimeStampHostTimeValid` is ignored.
        let output = CvTimeStamp {
            host_time: 9_000_000,
            ..CvTimeStamp::default()
        };
        let tick = tick_from_cv(&clock, &now, &output, PERIOD_60_HZ);
        assert_eq!(tick.timestamp, base);
        assert_eq!(tick.period, Duration::from_nanos(PERIOD_120_HZ_NS));
        assert_eq!(tick.target, base + tick.period);
    }

    #[test]
    fn a_missing_period_falls_back_to_the_given_native_period() {
        let clock = HostClock::from_pair(Instant::now(), 0);
        let tick = tick_from_cv(
            &clock,
            &CvTimeStamp::default(),
            &CvTimeStamp::default(),
            PERIOD_240_HZ,
        );
        assert_eq!(tick.period, PERIOD_240_HZ);
    }

    #[test]
    fn the_nominal_period_reads_corevideos_cvtime() {
        let time = |time_value, time_scale, flags| CvTime {
            time_value,
            time_scale,
            flags,
        };
        // NTSC (the header's example), the ProMotion panel (measured) and
        // 240 Hz.
        assert_eq!(
            cv_time_period(time(1001, 60_000, 0)),
            Some(Duration::from_nanos(16_683_333))
        );
        assert_eq!(
            cv_time_period(time(199_999, 24_000_000, 0)),
            Some(Duration::from_nanos(8_333_291))
        );
        assert_eq!(
            cv_time_period(time(1, 240, 0)),
            Some(Duration::from_nanos(4_166_666))
        );
        assert_eq!(cv_time_period(time(1, 60, CV_TIME_IS_INDEFINITE)), None);
        assert_eq!(cv_time_period(CvTime::default()), None);
        // Half a millisecond is no display's period: the default stands in.
        assert_eq!(cv_time_period(time(1, 2000, 0)), Some(DEFAULT_PERIOD));
    }

    #[test]
    fn the_output_stamps_period_wins_over_the_callback_stamps() {
        // Both stamps are flagged valid, with different periods: 60 Hz on
        // `inNow`, 120 Hz on `inOutputTime`.
        let clock = HostClock::from_pair(Instant::now(), 0);
        let tick = tick_from_cv(
            &clock,
            &stamped(2_000_000),
            &stamped(1_000_000),
            PERIOD_240_HZ,
        );
        assert_eq!(tick.period, Duration::from_nanos(PERIOD_120_HZ_NS));
    }

    #[test]
    fn a_flagged_period_under_a_millisecond_is_not_believed() {
        // 60,000 / 120,000,000 s is half a millisecond, which no display
        // refreshes at. The tick and the fallback kept for later callbacks
        // both take the default period, as the FrameScheduler would.
        let (fake, registry) = registry_over(FakeCv::with_nominal(&[(1, PERIOD_240_HZ)]));
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        link.start();
        let context = fake.context(1);
        context.on_callback(&stamped(60_000), &stamped(60_000));
        assert_eq!(context.nominal(), Some(DEFAULT_PERIOD));
        let ticks = sink.ticks();
        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks[0].period, DEFAULT_PERIOD);
        assert_eq!(ticks[0].target, ticks[0].timestamp + DEFAULT_PERIOD);
    }

    #[test]
    fn a_callback_stamp_without_a_valid_host_time_is_timed_at_the_callback() {
        // `inNow` holds host time 0 without `kCVTimeStampHostTimeValid`, and
        // there is no output time. Reading the 0 would report a vsync at
        // boot; the callback's own time stands in for it.
        let clock = HostClock::sample();
        let before = Instant::now();
        let tick = tick_from_cv(
            &clock,
            &CvTimeStamp::default(),
            &CvTimeStamp::default(),
            PERIOD_60_HZ,
        );
        let after = Instant::now();
        // The slack covers the clock pair's bracket (2 µs) many times over.
        let slack = Duration::from_millis(1);
        assert!(
            tick.timestamp + slack >= before && tick.timestamp <= after + slack,
            "V(k) is {:?} before the call",
            before.saturating_duration_since(tick.timestamp)
        );
    }

    #[test]
    fn a_late_callback_reports_the_vsync_on_the_output_grid() {
        // The output is at 100 ms and the callback runs at 97 ms, 5.33 ms
        // after V(k) = 100 − 8.33 ms: V(k) comes from the grid, not the
        // callback time.
        assert_eq!(
            latest_vsync_ns(OUTPUT_NS, 97_000_000, PERIOD_120_HZ_NS),
            OUTPUT_NS - PERIOD_120_HZ_NS
        );
    }

    #[test]
    fn an_output_two_periods_ahead_reports_two_periods_back() {
        assert_eq!(
            latest_vsync_ns(OUTPUT_NS, 85_000_000, PERIOD_120_HZ_NS),
            OUTPUT_NS - 2 * PERIOD_120_HZ_NS
        );
    }

    #[test]
    fn an_on_grid_callback_a_nanosecond_over_one_period_keeps_its_vsync() {
        // When `inNow` is on the grid, the truncated period and
        // per-stamp flooring put it 1 ns more than a period before the
        // output: V(k) is still `inNow`'s vsync, not a period earlier.
        assert_eq!(
            latest_vsync_ns(
                OUTPUT_NS,
                OUTPUT_NS - PERIOD_120_HZ_NS - 1,
                PERIOD_120_HZ_NS
            ),
            OUTPUT_NS - PERIOD_120_HZ_NS
        );
    }

    #[test]
    fn an_on_grid_callback_with_refresh_drift_keeps_its_vsync() {
        // Two periods before the output, with 500 ns of drift from the
        // nominal rate (`rateScalar` is not 1).
        assert_eq!(
            latest_vsync_ns(
                OUTPUT_NS,
                OUTPUT_NS - 2 * PERIOD_120_HZ_NS - 500,
                PERIOD_120_HZ_NS
            ),
            OUTPUT_NS - 2 * PERIOD_120_HZ_NS
        );
    }

    #[test]
    fn a_callback_within_the_tolerance_before_a_vsync_reports_that_vsync() {
        assert_eq!(
            latest_vsync_ns(
                OUTPUT_NS,
                OUTPUT_NS - PERIOD_120_HZ_NS - SNAP_TOLERANCE_NS,
                PERIOD_120_HZ_NS
            ),
            OUTPUT_NS - PERIOD_120_HZ_NS
        );
    }

    #[test]
    fn a_callback_just_past_the_tolerance_reports_the_earlier_vsync() {
        assert_eq!(
            latest_vsync_ns(
                OUTPUT_NS,
                OUTPUT_NS - PERIOD_120_HZ_NS - SNAP_TOLERANCE_NS - 1,
                PERIOD_120_HZ_NS
            ),
            OUTPUT_NS - 2 * PERIOD_120_HZ_NS
        );
    }

    #[test]
    fn a_delayed_callback_is_never_promoted_into_a_future_slot() {
        // The case: the output is 2 periods after V(k) = 83.33 ms and the
        // callback runs at 90 ms. The next vsync, 91.67 ms, is 1.67 ms in
        // the future; a quarter-period slack (2.08 ms) would report it as
        // V(k).
        assert_eq!(
            latest_vsync_ns(OUTPUT_NS, 90_000_000, PERIOD_120_HZ_NS),
            OUTPUT_NS - 2 * PERIOD_120_HZ_NS
        );
    }

    #[test]
    fn a_callback_at_or_after_its_output_reports_one_period_back() {
        // The output is never V(k) itself: a callback within the tolerance
        // of it, at it or a millisecond after it reports the vsync one
        // period before the output.
        for now_ns in [
            OUTPUT_NS - SNAP_TOLERANCE_NS,
            OUTPUT_NS,
            OUTPUT_NS + 1_000_000,
        ] {
            assert_eq!(
                latest_vsync_ns(OUTPUT_NS, now_ns, PERIOD_120_HZ_NS),
                OUTPUT_NS - PERIOD_120_HZ_NS,
                "callback at {now_ns}"
            );
        }
    }

    #[test]
    fn a_valid_output_time_anchors_the_tick() {
        // The clock pairs `base` with the output's host time, so the output
        // maps to `base`. The callback runs 24 000 ticks earlier: 1 ms on
        // Apple silicon and 24 µs at a 1:1 timebase, under one period on
        // either, so V(k) is one period before the output.
        let base = Instant::now() + Duration::from_secs(1);
        let output_ticks = 24_000_000;
        let clock = HostClock::from_pair(base, mach_ticks_to_host_ns(output_ticks));
        let now = CvTimeStamp {
            host_time: output_ticks - 24_000,
            flags: CV_HOST_TIME_VALID,
            ..CvTimeStamp::default()
        };
        let output = CvTimeStamp {
            host_time: output_ticks,
            video_time_scale: 120_000_000,
            video_refresh_period: 1_000_000,
            flags: CV_HOST_TIME_VALID | CV_REFRESH_PERIOD_VALID,
            ..CvTimeStamp::default()
        };
        let tick = tick_from_cv(&clock, &now, &output, PERIOD_60_HZ);
        let period = Duration::from_nanos(PERIOD_120_HZ_NS);
        assert_eq!(tick.period, period);
        assert_eq!(tick.timestamp, base - period);
        assert_eq!(tick.target, base, "V(k+1) is the output time");
    }

    /// The FrameScheduler of a window on this source, with the tick arrival
    /// that `LinkThread::register` reads from the source's kind: `Late`.
    fn cv_scheduler(period: Duration) -> FrameScheduler {
        let mut scheduler = FrameScheduler::new(SchedulerConfig::for_period(period));
        scheduler.set_tick_arrival(VsyncKind::CvDisplayLink.tick_arrival());
        scheduler
    }

    /// Feed a fresh 120 Hz scheduler the tick a callback at `now_ns`
    /// reports for an output at `OUTPUT_NS`, then a key press at `now_ns`,
    /// and step it there. Host ns `n` maps to `base + n`.
    fn step_after_callback(base: Instant, now_ns: u64) -> (FrameScheduler, Decision) {
        let period = Duration::from_nanos(PERIOD_120_HZ_NS);
        let clock = HostClock::from_pair(base, 0);
        let tick = tick_on_output_grid(&clock, now_ns, Some(OUTPUT_NS), None, period);
        let mut scheduler = cv_scheduler(period);
        scheduler.observe(SchedulerEvent::Link(tick));
        let now = base + Duration::from_nanos(now_ns);
        scheduler.observe(SchedulerEvent::Input {
            at: now,
            received: now,
            pointer: false,
        });
        let decision = scheduler.step(now);
        (scheduler, decision)
    }

    #[test]
    fn a_delayed_callback_two_periods_ahead_produces_at_once_for_the_next_vsync() {
        let base = Instant::now();
        let at = |ns: u64| base + Duration::from_nanos(ns);
        // The case: V(k) = 83.33 ms and the callback runs at 90 ms. The
        // key press produces at once, in the slot that began at V(k), for
        // the next vsync, 91.67 ms. A quarter-period slack would report
        // V(k) = 91.67 ms and hold the key press until then.
        let (_, decision) = step_after_callback(base, 90_000_000);
        let Decision::Produce(frame) = decision else {
            panic!("expected Produce, got {decision:?}");
        };
        assert_eq!(frame.info.begin, at(OUTPUT_NS - 2 * PERIOD_120_HZ_NS));
        assert_eq!(frame.info.target, at(OUTPUT_NS - PERIOD_120_HZ_NS));
        // Just past the tolerance before 91.67 ms: V(k) is still 83.33 ms,
        // the key press still produces at once, and the frame is labelled
        // with the vsync it can make (the scheduler's 250 µs jitter rule).
        let (_, decision) =
            step_after_callback(base, OUTPUT_NS - PERIOD_120_HZ_NS - SNAP_TOLERANCE_NS - 1);
        let Decision::Produce(frame) = decision else {
            panic!("expected Produce, got {decision:?}");
        };
        assert_eq!(frame.info.target, at(OUTPUT_NS));
    }

    #[test]
    fn a_callback_within_the_tolerance_waits_at_most_the_tolerance() {
        // At the tolerance, V(k) snaps forward to 91.67 ms, 50 µs after the
        // callback: the key press waits those 50 µs, never a slot.
        let base = Instant::now();
        let at = |ns: u64| base + Duration::from_nanos(ns);
        let vsync = OUTPUT_NS - PERIOD_120_HZ_NS;
        let (mut scheduler, decision) = step_after_callback(base, vsync - SNAP_TOLERANCE_NS);
        assert_eq!(decision, Decision::WaitUntil(at(vsync)));
        let Decision::Produce(frame) = scheduler.step(at(vsync)) else {
            panic!("the key press produces at V(k)");
        };
        assert_eq!(frame.info.begin, at(vsync));
        assert_eq!(frame.info.target, at(OUTPUT_NS));
    }

    /// A CoreVideo stand-in. Links are numbered from 1 in creation order,
    /// and a test fires a link's callback through the context it was
    /// created with ([`FakeCv::context`]).
    #[derive(Default)]
    struct FakeCv {
        log: Mutex<FakeLog>,
        /// Whether a stop holds its caller, and how many callers it holds.
        stops: Mutex<HeldStops>,
        stops_changed: Condvar,
    }

    #[derive(Default)]
    struct HeldStops {
        held: bool,
        callers: usize,
    }

    /// Releases a [`FakeCv`]'s held stops when dropped, so that a failed
    /// assertion leaves no thread blocked in one.
    struct StopsHeld<'a>(&'a FakeCv);

    impl Drop for StopsHeld<'_> {
        fn drop(&mut self) {
            let mut stops = self.0.stops.lock().unwrap_or_else(PoisonError::into_inner);
            stops.held = false;
            self.0.stops_changed.notify_all();
        }
    }

    /// A call that a [`FakeCv`] completed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Call {
        Start(usize),
        Stop(usize),
    }

    #[derive(Default)]
    struct FakeLog {
        /// Every link created: the display it was created for, and its
        /// context.
        created: Vec<(u32, &'static SourceContext)>,
        /// The links started and not stopped since.
        running: Vec<usize>,
        /// Every `set_display` that took: (link, display).
        pointed: Vec<(usize, u32)>,
        /// Every `set_display` that was refused: (link, display).
        refused: Vec<(usize, u32)>,
        /// Every start request, by link, in the order made.
        starts: Vec<usize>,
        /// Every start and stop, in the order they completed.
        calls: Vec<Call>,
        /// Links whose start CoreVideo refuses.
        start_fails: Vec<usize>,
        /// Displays whose link creation fails.
        refuse: Vec<u32>,
        /// Whether a link serves only the display it was created for, as a
        /// CoreVideo link serves only its creation set: `set_display`
        /// refuses any other display.
        single_display: bool,
        /// Each display's nominal refresh period.
        nominal: Vec<(u32, Duration)>,
    }

    impl FakeLog {
        /// `display_id`'s nominal refresh period, when the test gave it one.
        fn nominal_of(&self, display_id: u32) -> Option<Duration> {
            self.nominal
                .iter()
                .find(|(display, _)| *display == display_id)
                .map(|&(_, period)| period)
        }
    }

    impl FakeCv {
        fn with(log: FakeLog) -> Self {
            Self {
                log: Mutex::new(log),
                ..Self::default()
            }
        }

        /// Make every stop hold its caller, as `CVDisplayLinkStop` can,
        /// until the returned guard is dropped.
        fn hold_stops(&self) -> StopsHeld<'_> {
            self.stops
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .held = true;
            StopsHeld(self)
        }

        /// Whether a stop holds a caller, waiting up to `timeout` for one.
        fn holds_a_stop(&self, timeout: Duration) -> bool {
            let stops = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
            let (stops, _) = self
                .stops_changed
                .wait_timeout_while(stops, timeout, |stops| stops.callers == 0)
                .unwrap_or_else(PoisonError::into_inner);
            stops.callers > 0
        }

        /// Wait until no stop is in progress, as the real backend's calls
        /// on a pooled link wait for `LINK_CALLS`, which a stop holds.
        fn wait_for_stops(&self) {
            let stops = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
            drop(
                self.stops_changed
                    .wait_while(stops, |stops| stops.callers > 0)
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }

        fn refusing(display_id: u32) -> Self {
            Self::with(FakeLog {
                refuse: vec![display_id],
                ..FakeLog::default()
            })
        }

        fn with_nominal(periods: &[(u32, Duration)]) -> Self {
            Self::with(FakeLog {
                nominal: periods.to_vec(),
                ..FakeLog::default()
            })
        }

        /// Links that serve only the display they were created for.
        fn single_display() -> Self {
            Self::with(FakeLog {
                single_display: true,
                ..FakeLog::default()
            })
        }

        /// Links `links` (numbered from 1) refuse to start.
        fn failing_to_start(links: &[usize]) -> Self {
            Self::with(FakeLog {
                start_fails: links.to_vec(),
                ..FakeLog::default()
            })
        }

        /// Every link starts when asked from here on.
        fn let_starts_take(&self) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .start_fails
                .clear();
        }

        fn read<R>(&self, f: impl FnOnce(&FakeLog) -> R) -> R {
            f(&self.log.lock().unwrap_or_else(PoisonError::into_inner))
        }

        /// Change `display_id`'s mode in place, as System Settings does: the
        /// display keeps its id, so nothing retargets.
        fn set_nominal(&self, display_id: u32, period: Duration) {
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            log.nominal.retain(|(display, _)| *display != display_id);
            log.nominal.push((display_id, period));
        }

        /// The context of link `link` (numbered from 1), to fire its callback.
        fn context(&self, link: usize) -> &'static SourceContext {
            self.read(|log| log.created[link - 1].1)
        }
    }

    fn number(link: CvLinkPtr) -> usize {
        link.0.addr()
    }

    impl CvBackend for FakeCv {
        fn create(
            &self,
            display_id: u32,
            context: &'static SourceContext,
        ) -> Result<(CvLinkPtr, Option<Duration>), LinkError> {
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            if log.refuse.contains(&display_id) {
                return Err(LinkError::CreateFailed(-6660));
            }
            log.created.push((display_id, context));
            let link = CvLinkPtr(std::ptr::without_provenance_mut(log.created.len()));
            Ok((link, log.nominal_of(display_id)))
        }

        fn set_display(&self, link: CvLinkPtr, display_id: u32) -> Result<(), LinkError> {
            self.wait_for_stops();
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            let link = number(link);
            if log.single_display && log.created[link - 1].0 != display_id {
                log.refused.push((link, display_id));
                // kCVReturnInvalidDisplay, CoreVideo's refusal (measured).
                return Err(LinkError::CreateFailed(-6670));
            }
            log.pointed.push((link, display_id));
            Ok(())
        }

        fn start(&self, link: CvLinkPtr, context: &SourceContext) {
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            let link = number(link);
            log.starts.push(link);
            log.calls.push(Call::Start(link));
            // As CoreVideo: a refused start leaves the link stopped, and
            // the context records whether this start took.
            let failed = log.start_fails.contains(&link);
            context.set_start_failed(failed);
            if !failed && !log.running.contains(&link) {
                log.running.push(link);
            }
        }

        fn stop(&self, link: CvLinkPtr) {
            {
                let mut stops = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
                stops.callers += 1;
                self.stops_changed.notify_all();
                let mut stops = self
                    .stops_changed
                    .wait_while(stops, |stops| stops.held)
                    .unwrap_or_else(PoisonError::into_inner);
                stops.callers -= 1;
                self.stops_changed.notify_all();
            }
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            let link = number(link);
            log.running.retain(|&running| running != link);
            log.calls.push(Call::Stop(link));
        }

        fn nominal_period(&self, link: CvLinkPtr) -> Option<Duration> {
            self.wait_for_stops();
            let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            let link = number(link);
            // The display the link points at: its last `set_display`, else
            // the display it was created for.
            let display = log
                .pointed
                .iter()
                .rev()
                .find(|(pointed, _)| *pointed == link)
                .map_or(log.created[link - 1].0, |&(_, display)| display);
            log.nominal_of(display)
        }
    }

    /// A registry over `fake`, leaked for the `'static` borrow that
    /// registrations hold (a few bytes per test). Its starts and stops are
    /// made on the caller's thread, so a test reads their effect as soon as
    /// the registry returns.
    fn registry_over(fake: FakeCv) -> (Arc<FakeCv>, &'static CvRegistry) {
        static INLINE: CvControl = CvControl::Inline;
        let fake = Arc::new(fake);
        let backend: Arc<dyn CvBackend> = fake.clone();
        let registry: &'static CvRegistry =
            Box::leak(Box::new(CvRegistry::with_control(backend, &INLINE)));
        (fake, registry)
    }

    /// A registry over `fake` whose starts and stops are made on a control
    /// thread of its own, as the process's registry makes them on
    /// `kui-cv-ctl`. A test that holds a stop there holds no other test's
    /// calls. Both are leaked, as `registry_over` leaks its registry: the
    /// thread sleeps in its channel's receive once the test is over.
    fn registry_on_its_own_thread(fake: &Arc<FakeCv>) -> (&'static CvRegistry, &'static CvControl) {
        let control: &'static CvControl = Box::leak(Box::new(CvControl::spawn_thread()));
        let backend: Arc<dyn CvBackend> = fake.clone();
        let registry: &'static CvRegistry =
            Box::leak(Box::new(CvRegistry::with_control(backend, control)));
        (registry, control)
    }

    /// Wait until `control` has run every start and stop posted to it so
    /// far.
    fn requests_ran(control: &CvControl) {
        let (ran, done) = mpsc::channel();
        control.post(move || {
            let _ = ran.send(());
        });
        done.recv_timeout(Duration::from_secs(2))
            .expect("the control thread ran its jobs within 2 s");
    }

    /// [`requests_ran`] for the process's control thread, where a registry
    /// over CoreVideo makes its calls.
    fn cv_requests_ran() {
        requests_ran(CvControl::global());
    }

    #[test]
    fn a_blocking_cv_stop_holds_neither_the_caller_nor_the_link_run_loop() {
        // `CVDisplayLinkStop` can hold its caller for most of a display
        // period (`CoreVideo::stop`). The fake's holds it until released.
        let fake = Arc::new(FakeCv::default());
        let (registry, control) = registry_on_its_own_thread(&fake);
        let (_, sink) = recording();
        let mut link = CvDisplayLink::register(registry, 7, sink).expect("registered");
        let held = fake.hold_stops();
        // A window that goes idle and wakes again, on a thread of its own
        // so that a caller held by the stop fails the test, not hangs it.
        let (returned, caller) = mpsc::channel();
        std::thread::spawn(move || {
            link.start();
            link.stop();
            link.start();
            let _ = returned.send(link);
        });
        let link = caller
            .recv_timeout(Duration::from_secs(2))
            .expect("the caller of a blocking stop returned within 2 s");
        assert!(
            fake.holds_a_stop(Duration::from_secs(2)),
            "the stop was never made"
        );
        // With that stop held, a window opens on another display and
        // starts: another link, link 2, and a start of its own. On a
        // thread of its own too, so that a held caller fails the test.
        let (returned, other_caller) = mpsc::channel();
        std::thread::spawn(move || {
            let (_, sink) = recording();
            let other = CvDisplayLink::register(registry, 8, sink).map(|mut other| {
                other.start();
                other
            });
            let _ = returned.send(other);
        });
        let other = other_caller.recv_timeout(Duration::from_secs(2));
        // The link run loop delivers the view links' ticks: it keeps
        // running its jobs while the stop is held.
        let (ran, probe) = mpsc::channel();
        LinkRunLoop::global().perform(move || {
            let _ = ran.send(());
        });
        let probed = probe.recv_timeout(Duration::from_secs(2));
        // The control thread makes one call at a time, whatever the link,
        // and it is inside the stop: link 2's start waits for that stop as
        // link 1's second start does (`CvControl::global`). A control that
        // let another link's calls pass a stop would make link 2's start
        // on another thread. These 50 ms are that thread's head start,
        // counted from the return of the call that asked for the start.
        let head_start = Instant::now() + Duration::from_millis(50);
        while Instant::now() < head_start && fake.read(|log| log.calls.len()) == 1 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let while_held = fake.read(|log| log.calls.clone());
        let still_held = fake.holds_a_stop(Duration::ZERO);
        drop(held);
        let other = other
            .expect("the caller of a start on another link returned within 2 s of a held stop")
            .expect("registered");
        assert!(
            probed.is_ok(),
            "a blocking CV stop held the link run loop for 2 s"
        );
        assert!(still_held, "the stop returned while it was held");
        assert_eq!(
            while_held,
            [Call::Start(1)],
            "the later starts wait their turn behind the stop, link 2's as link 1's"
        );
        // Released, the calls complete in the order they were asked for,
        // which ends with both links started.
        requests_ran(control);
        assert_eq!(
            fake.read(|log| log.calls.clone()),
            [
                Call::Start(1),
                Call::Stop(1),
                Call::Start(1),
                Call::Start(2)
            ]
        );
        assert_eq!(fake.read(|log| log.running.clone()), [1, 2]);
        assert!(link.is_running() && other.is_running());
    }

    #[test]
    fn the_control_thread_runs_its_jobs_in_order_at_user_interactive_qos() {
        let (ran, done) = mpsc::channel();
        for n in 0..100_u32 {
            let ran = ran.clone();
            CvControl::global().post(move || {
                let name = std::thread::current().name().map(str::to_owned);
                let interactive = crate::qos::current_thread_is_user_interactive();
                let _ = ran.send((n, name, interactive));
            });
        }
        for expected in 0..100_u32 {
            let (n, name, interactive) = done
                .recv_timeout(Duration::from_secs(2))
                .expect("the job ran within 2 s");
            assert_eq!(n, expected);
            assert_eq!(name.as_deref(), Some("kui-cv-ctl"));
            assert!(interactive, "kui-cv-ctl runs below user-interactive QoS");
        }
    }

    #[test]
    fn a_displays_first_link_does_not_wait_for_a_stop_held_on_another_link() {
        // Display 1's window goes idle, and its link's stop holds the
        // control thread (`CoreVideo::stop`) and, with it, the lock that
        // keeps the calls on a pooled link apart. A window then opens on
        // display 2. Display 1's link is still in use, so display 2 gets a
        // new one, which nothing else can reach yet: reading its period
        // waits for no one. A registration that waited here would wait
        // with the registry locked, and hold the link thread's next start
        // or stop of a CV window for as long.
        let fake = Arc::new(FakeCv::with_nominal(&[(2, PERIOD_240_HZ)]));
        let (registry, control) = registry_on_its_own_thread(&fake);
        let (_, sink) = recording();
        let mut idle = CvDisplayLink::register(registry, 1, sink).expect("registered");
        let held = fake.hold_stops();
        idle.start();
        idle.stop();
        assert!(
            fake.holds_a_stop(Duration::from_secs(2)),
            "the stop was never made"
        );
        // On a thread of its own, so that a call held by the stop fails the
        // test, not hangs it: the registration, then the start that the
        // link thread makes when the idle window wakes.
        let (returned, caller) = mpsc::channel();
        std::thread::spawn(move || {
            let (_, sink) = recording();
            let window = CvDisplayLink::register(registry, 2, sink);
            idle.start();
            let _ = returned.send((window, idle));
        });
        let returned = caller.recv_timeout(Duration::from_secs(2));
        let still_held = fake.holds_a_stop(Duration::ZERO);
        drop(held);
        let (window, idle) =
            returned.expect("a display's first link waited 2 s for a stop held on another link");
        let window = window.expect("registered");
        assert!(still_held, "the stop returned while it was held");
        assert_eq!(fake.read(|log| log.created.len()), 2);
        assert_eq!(
            fake.context(2).nominal(),
            Some(PERIOD_240_HZ),
            "the new link's period was read all the same"
        );
        requests_ran(control);
        assert_eq!(
            fake.read(|log| log.calls.clone()),
            [Call::Start(1), Call::Stop(1), Call::Start(1)]
        );
        drop(window);
        drop(idle);
    }

    #[test]
    fn windows_on_one_display_share_one_link_and_one_context() {
        let (fake, registry) = registry_over(FakeCv::default());
        let (first, first_sink) = recording();
        let (second, second_sink) = recording();
        let mut a = CvDisplayLink::register(registry, 7, first_sink).expect("registered");
        let mut b = CvDisplayLink::register(registry, 7, second_sink).expect("registered");
        assert_eq!(
            fake.read(|log| log.created.len()),
            1,
            "one link for display 7"
        );
        assert_eq!(registry.contexts_allocated(), 1);
        a.start();
        b.start();
        assert_eq!(fake.read(|log| log.running.clone()), [1], "started once");
        let at = Instant::now();
        fake.context(1).deliver(tick_at(at, PERIOD_60_HZ));
        assert_eq!((first.ticks().len(), second.ticks().len()), (1, 1));
        a.stop();
        assert_eq!(fake.read(|log| log.running.clone()), [1], "b still runs");
        fake.context(1)
            .deliver(tick_at(at + PERIOD_60_HZ, PERIOD_60_HZ));
        assert_eq!(
            (first.ticks().len(), second.ticks().len()),
            (1, 2),
            "a stopped registration gets no tick"
        );
        b.stop();
        assert!(
            fake.read(|log| log.running.is_empty()),
            "no registration runs, so the link stops"
        );
    }

    #[test]
    fn repeated_window_cycles_reuse_one_link_and_one_context() {
        let (fake, registry) = registry_over(FakeCv::default());
        for _ in 0..50 {
            let (sink, dyn_sink) = recording();
            let mut link = CvDisplayLink::register(registry, 7, dyn_sink).expect("registered");
            link.start();
            fake.context(1)
                .deliver(tick_at(Instant::now(), PERIOD_60_HZ));
            assert_eq!(sink.ticks().len(), 1);
            drop(link);
            assert_eq!(
                Arc::strong_count(&sink),
                1,
                "dropping the registration frees its sink"
            );
        }
        assert_eq!(
            fake.read(|log| log.created.len()),
            1,
            "50 windows, one link"
        );
        assert_eq!(registry.contexts_allocated(), 1, "and one context");
        assert!(
            fake.read(|log| log.running.is_empty()),
            "the last window left, so the link is stopped"
        );
        assert_eq!(
            registry.sources(),
            (0, 1),
            "no display in use; the link is parked"
        );
    }

    #[test]
    fn links_are_bounded_by_the_displays_in_use_at_once() {
        let (fake, registry) = registry_over(FakeCv::default());
        let (_, sink) = recording();
        drop(CvDisplayLink::register(registry, 7, sink).expect("registered"));
        let (_, sink) = recording();
        let nine = CvDisplayLink::register(registry, 9, sink).expect("registered");
        assert_eq!(
            fake.read(|log| log.created.len()),
            1,
            "the parked link serves display 9"
        );
        assert_eq!(fake.read(|log| log.pointed.clone()), [(1, 9)]);
        let (_, sink) = recording();
        let eleven = CvDisplayLink::register(registry, 11, sink).expect("registered");
        assert_eq!(
            fake.read(|log| log.created.len()),
            2,
            "two displays in use, two links"
        );
        drop(nine);
        drop(eleven);
        assert_eq!(registry.sources(), (0, 2));
        let (_, sink) = recording();
        let thirteen = CvDisplayLink::register(registry, 13, sink).expect("registered");
        assert_eq!(fake.read(|log| log.created.len()), 2, "a parked link again");
        assert_eq!(
            fake.read(|log| log.pointed.clone()),
            [(1, 9), (2, 13)],
            "the link parked last is taken first"
        );
        assert_eq!(registry.contexts_allocated(), 2);
        drop(thirteen);
    }

    #[test]
    fn display_zero_takes_a_parked_link_where_it_is() {
        // `0` is every active display, so a parked link serves it without
        // being pointed anywhere, whatever display it last served.
        let (fake, registry) = registry_over(FakeCv::single_display());
        let (_, sink) = recording();
        drop(CvDisplayLink::register(registry, 7, sink).expect("registered"));
        let (_, sink) = recording();
        let any = CvDisplayLink::register(registry, 0, sink).expect("registered");
        assert_eq!(fake.read(|log| log.created.len()), 1);
        assert!(fake.read(|log| log.pointed.is_empty() && log.refused.is_empty()));
        assert_eq!(registry.sources(), (1, 0));
        drop(any);
    }

    #[test]
    fn a_failed_link_creation_keeps_no_extra_context() {
        let (fake, registry) = registry_over(FakeCv::refusing(5));
        for _ in 0..3 {
            let (_, sink) = recording();
            assert_eq!(
                CvDisplayLink::register(registry, 5, sink).err(),
                Some(LinkError::CreateFailed(-6660))
            );
        }
        assert_eq!(
            registry.contexts_allocated(),
            1,
            "the failed context is reused"
        );
        let (_, sink) = recording();
        let link = CvDisplayLink::register(registry, 7, sink).expect("display 7 works");
        assert_eq!(
            registry.contexts_allocated(),
            1,
            "the spare serves display 7"
        );
        assert_eq!(fake.read(|log| log.created.len()), 1);
        drop(link);
    }

    #[test]
    fn a_parked_link_that_refuses_a_display_gives_way_to_a_new_link() {
        // W1 opens on display 7 and closes, which parks display 7's link.
        // W2 then opens on display 9, which that link cannot be pointed at.
        let (fake, registry) = registry_over(FakeCv::single_display());
        let (_, sink) = recording();
        drop(CvDisplayLink::register(registry, 7, sink).expect("registered"));
        let (_, sink) = recording();
        let nine =
            CvDisplayLink::register(registry, 9, sink).expect("display 9 gets a link of its own");
        assert_eq!(
            fake.read(|log| log.refused.clone()),
            [(1, 9)],
            "the parked link was tried first"
        );
        assert_eq!(fake.read(|log| log.created.len()), 2);
        assert_eq!(registry.sources(), (1, 1), "the refusing link stays parked");
        // The parked link still serves the display it can.
        let (_, sink) = recording();
        let seven = CvDisplayLink::register(registry, 7, sink).expect("registered");
        assert_eq!(
            fake.read(|log| log.created.len()),
            2,
            "display 7 reuses its parked link"
        );
        assert_eq!(registry.sources(), (2, 0));
        drop(nine);
        drop(seven);
    }

    #[test]
    fn links_that_serve_one_display_each_stay_bounded_across_window_cycles() {
        // Windows open and close on two displays in turn. Each display's
        // link refuses the other display, so the link parked last is never
        // the one the next window needs: every parked link is tried before
        // a new one is made.
        let (fake, registry) = registry_over(FakeCv::single_display());
        for _ in 0..50 {
            for (display, link) in [(7, 1), (9, 2)] {
                let (sink, dyn_sink) = recording();
                let mut window =
                    CvDisplayLink::register(registry, display, dyn_sink).expect("registered");
                window.start();
                fake.context(link)
                    .deliver(tick_at(Instant::now(), PERIOD_60_HZ));
                assert_eq!(sink.ticks().len(), 1);
            }
        }
        assert_eq!(
            fake.read(|log| log.created.len()),
            2,
            "100 windows on 2 displays, 2 links"
        );
        assert_eq!(registry.contexts_allocated(), 2);
        assert_eq!(registry.sources(), (0, 2));
    }

    #[test]
    fn a_refused_parked_link_stays_parked_when_no_link_can_be_made() {
        let (fake, registry) = registry_over(FakeCv::with(FakeLog {
            refuse: vec![9],
            single_display: true,
            ..FakeLog::default()
        }));
        let (_, sink) = recording();
        drop(CvDisplayLink::register(registry, 7, sink).expect("registered"));
        for _ in 0..3 {
            let (_, sink) = recording();
            assert_eq!(
                CvDisplayLink::register(registry, 9, sink).err(),
                Some(LinkError::CreateFailed(-6660)),
                "the creation's error, not the parked link's refusal"
            );
        }
        assert_eq!(
            registry.sources(),
            (0, 1),
            "display 7's link is still parked"
        );
        assert_eq!(
            registry.contexts_allocated(),
            2,
            "the failed creations share one spare context"
        );
        let (_, sink) = recording();
        let seven = CvDisplayLink::register(registry, 7, sink)
            .expect("the parked link still serves display 7");
        assert_eq!(fake.read(|log| log.created.len()), 1);
        let (_, sink) = recording();
        let eleven = CvDisplayLink::register(registry, 11, sink).expect("registered");
        assert_eq!(
            registry.contexts_allocated(),
            2,
            "the spare serves display 11"
        );
        drop(seven);
        drop(eleven);
    }

    /// [`MAX_LINKS`] as a display id.
    fn max_links() -> u32 {
        u32::try_from(MAX_LINKS).expect("a small cap")
    }

    #[test]
    fn the_link_pool_is_capped_when_every_parked_link_refuses_a_new_display() {
        // Windows open and close on one new display after another, and each
        // display's link refuses every other display: no parked link is
        // ever reused, so every display costs a link and a context.
        let (fake, registry) = registry_over(FakeCv::single_display());
        for display in 1..=max_links() {
            let (_, sink) = recording();
            drop(CvDisplayLink::register(registry, display, sink).expect("registered"));
        }
        assert_eq!(fake.read(|log| log.created.len()), MAX_LINKS);
        assert_eq!(registry.contexts_allocated(), MAX_LINKS);
        // One display more: no link is made, and no context is leaked.
        for _ in 0..3 {
            let (_, sink) = recording();
            assert_eq!(
                CvDisplayLink::register(registry, max_links() + 1, sink).err(),
                Some(LinkError::CreateFailed(CV_RETURN_ALLOCATION_FAILED))
            );
        }
        assert_eq!(
            fake.read(|log| log.created.len()),
            MAX_LINKS,
            "a link was made past the cap"
        );
        assert_eq!(
            registry.contexts_allocated(),
            MAX_LINKS,
            "a context was leaked past the cap"
        );
        assert_eq!(
            registry.sources(),
            (0, MAX_LINKS),
            "the refusing links stay parked"
        );
        // Each parked link still serves its own display.
        let (sink, dyn_sink) = recording();
        let mut first = CvDisplayLink::register(registry, 1, dyn_sink)
            .expect("display 1's parked link serves it past the cap");
        first.start();
        fake.context(1)
            .deliver(tick_at(Instant::now(), PERIOD_60_HZ));
        assert_eq!(sink.ticks().len(), 1);
        assert_eq!(registry.sources(), (1, MAX_LINKS - 1));
        assert_eq!(registry.contexts_allocated(), MAX_LINKS);
    }

    #[test]
    fn the_cap_counts_links_in_use_and_a_retarget_past_it_leaves_the_window_in_place() {
        // Every second display keeps its window, so half the pool is in use
        // and half is parked. Link n serves display n.
        let (fake, registry) = registry_over(FakeCv::single_display());
        let mut open = Vec::new();
        for display in 1..=max_links() {
            let (sink, dyn_sink) = recording();
            let link = CvDisplayLink::register(registry, display, dyn_sink).expect("registered");
            if display % 2 == 0 {
                open.push((link, sink));
            }
        }
        assert_eq!(registry.sources(), (MAX_LINKS / 2, MAX_LINKS / 2));
        let (mut window, sink) = open.pop().expect("a window on the last display");
        window.start();
        assert_eq!(
            window.retarget_handle().retarget(max_links() + 1),
            Err(LinkError::CreateFailed(CV_RETURN_ALLOCATION_FAILED))
        );
        assert_eq!(fake.read(|log| log.created.len()), MAX_LINKS);
        assert_eq!(registry.contexts_allocated(), MAX_LINKS);
        // The window is still on its display's link, and still ticks.
        assert_eq!(fake.read(|log| log.running.clone()), [MAX_LINKS]);
        fake.context(MAX_LINKS)
            .deliver(tick_at(Instant::now(), PERIOD_60_HZ));
        assert_eq!(sink.ticks().len(), 1);
    }

    #[test]
    fn a_retarget_past_a_parked_link_that_refuses_the_display_gets_a_new_link() {
        let (fake, registry) = registry_over(FakeCv::single_display());
        let (_, first_sink) = recording();
        let first = CvDisplayLink::register(registry, 1, first_sink).expect("registered");
        let (sink, dyn_sink) = recording();
        let mut second = CvDisplayLink::register(registry, 2, dyn_sink).expect("registered");
        second.start();
        // Display 1's link is parked, and the second window moves to
        // display 3, which that link cannot be pointed at.
        drop(first);
        second
            .retarget_handle()
            .retarget(3)
            .expect("display 3 gets a link of its own");
        assert_eq!(fake.read(|log| log.refused.clone()), [(1, 3)]);
        assert_eq!(fake.read(|log| log.created.len()), 3);
        assert_eq!(
            fake.read(|log| log.running.clone()),
            [3],
            "the running state moved to the new link"
        );
        assert_eq!(
            registry.sources(),
            (1, 2),
            "the links of displays 1 and 2 are parked"
        );
        fake.context(3)
            .deliver(tick_at(Instant::now(), PERIOD_60_HZ));
        assert_eq!(sink.ticks().len(), 1);
    }

    #[test]
    fn a_retarget_moves_the_registration_and_its_running_state() {
        let (fake, registry) = registry_over(FakeCv::default());
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        let retarget = link.retarget_handle();
        retarget.retarget(1).expect("its own display");
        assert_eq!(
            fake.read(|log| log.created.len()),
            1,
            "a retarget to its display is a no-op"
        );
        retarget.retarget(2).expect("display 2 gets a link");
        assert!(
            fake.read(|log| log.running.is_empty()),
            "a stopped registration starts nothing"
        );
        assert_eq!(registry.sources(), (1, 1), "display 1's link is parked");
        link.start();
        assert_eq!(fake.read(|log| log.running.clone()), [2]);
        retarget
            .retarget(1)
            .expect("display 1 reuses the parked link");
        assert_eq!(fake.read(|log| log.created.len()), 2);
        assert_eq!(
            fake.read(|log| log.running.clone()),
            [1],
            "the running state moved with the registration"
        );
        let at = Instant::now();
        fake.context(2).deliver(tick_at(at, PERIOD_60_HZ));
        assert!(sink.ticks().is_empty(), "the old link reaches no one");
        fake.context(1).deliver(tick_at(at, PERIOD_60_HZ));
        assert_eq!(sink.ticks().len(), 1);
        drop(link);
        retarget
            .retarget(3)
            .expect("a retarget after the drop is a no-op");
        assert_eq!(registry.sources(), (0, 2));
    }

    #[test]
    fn a_retarget_asks_for_the_new_links_start_before_the_old_links_stop() {
        // A stop can hold the control thread for most of a display period
        // (`CoreVideo::stop`), and that thread makes its calls in the order
        // they were asked for. Asked for first, the stop of the link a
        // window leaves would delay the window's first tick on its new
        // display by that long. The fake's calls are made on the caller's
        // thread here, so it completes them in the order the registry asks.
        let (fake, registry) = registry_over(FakeCv::default());
        let (_, sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, sink).expect("registered");
        let retarget = link.retarget_handle();
        link.start();
        // Onto a display with no source: a new link.
        retarget.retarget(2).expect("display 2 gets a link");
        assert_eq!(
            fake.read(|log| log.calls.clone()),
            [Call::Start(1), Call::Start(2), Call::Stop(1)],
            "display 2's start was asked for behind display 1's stop"
        );
        // And back, onto the link that was parked a moment ago.
        retarget
            .retarget(1)
            .expect("display 1 reuses the parked link");
        assert_eq!(fake.read(|log| log.created.len()), 2);
        assert_eq!(
            fake.read(|log| log.calls[3..].to_vec()),
            [Call::Start(1), Call::Stop(2)],
            "display 1's start was asked for behind display 2's stop"
        );
    }

    #[test]
    fn a_window_moved_to_a_120_hz_display_adopts_its_period() {
        // Forced CV, no window: the registration moves from display 1
        // (60 Hz) to display 2 (120 Hz), and the FrameScheduler that the
        // window's ticks feed re-anchors on display 2's period through the
        // ordinary tick path.
        let period_120 = Duration::from_nanos(PERIOD_120_HZ_NS);
        let (fake, registry) = registry_over(FakeCv::default());
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        let retarget = link.retarget_handle();
        link.start();
        let v = Instant::now();
        for n in 0..2 {
            fake.context(1)
                .deliver(tick_at(v + PERIOD_60_HZ * n, PERIOD_60_HZ));
        }
        // The window crosses onto display 2 between two 60 Hz vsyncs.
        retarget.retarget(2).expect("display 2 gets a link");
        fake.context(1)
            .deliver(tick_at(v + PERIOD_60_HZ * 2, PERIOD_60_HZ));
        let moved = v + PERIOD_60_HZ + Duration::from_millis(4);
        for n in 0..4 {
            fake.context(2)
                .deliver(tick_at(moved + period_120 * n, period_120));
        }
        let ticks = sink.ticks();
        assert_eq!(
            ticks.len(),
            6,
            "2 ticks from display 1, then 4 from display 2; none from display 1 after the move"
        );
        let mut scheduler = cv_scheduler(PERIOD_60_HZ);
        for tick in ticks {
            scheduler.observe(SchedulerEvent::Link(tick));
        }
        // The first 120 Hz tick falls within half an old period of the last
        // 60 Hz one and is dropped as a duplicate; the second is adopted.
        assert_eq!(scheduler.config().period, period_120);
        let last = moved + period_120 * 3;
        let now = last + Duration::from_micros(100);
        scheduler.observe(SchedulerEvent::Input {
            at: now,
            received: now,
            pointer: false,
        });
        let Decision::Produce(frame) = scheduler.step(now) else {
            panic!("a frame after the move produces at once");
        };
        assert_eq!(frame.info.period, period_120);
        assert_eq!(frame.info.begin, last);
        assert_eq!(
            frame.info.target,
            last + period_120,
            "paced on the 120 Hz grid"
        );
        assert_eq!(
            fake.read(|log| log.running.clone()),
            [2],
            "display 1's link stopped; display 2's runs"
        );
    }

    #[test]
    fn a_window_moved_to_a_240_hz_display_adopts_its_period() {
        // Retargeting to a faster display: the registration moves from
        // display 1 (120 Hz) to display 2 (240 Hz), whose link reads its
        // nominal period, and the FrameScheduler that the window's ticks
        // feed re-anchors on 4.167 ms through the ordinary tick path.
        let period_120 = Duration::from_nanos(PERIOD_120_HZ_NS);
        let (fake, registry) =
            registry_over(FakeCv::with_nominal(&[(1, period_120), (2, PERIOD_240_HZ)]));
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        let retarget = link.retarget_handle();
        link.start();
        let v = Instant::now();
        for n in 0..2 {
            fake.context(1)
                .deliver(tick_at(v + period_120 * n, period_120));
        }
        // The window crosses onto display 2 between two 120 Hz vsyncs.
        retarget.retarget(2).expect("display 2 gets a link");
        assert_eq!(fake.context(2).nominal(), Some(PERIOD_240_HZ));
        fake.context(1)
            .deliver(tick_at(v + period_120 * 2, period_120));
        let moved = v + period_120 + Duration::from_millis(2);
        for n in 0..4 {
            fake.context(2)
                .deliver(tick_at(moved + PERIOD_240_HZ * n, PERIOD_240_HZ));
        }
        let ticks = sink.ticks();
        assert_eq!(
            ticks.len(),
            6,
            "2 ticks from display 1, then 4 from display 2; none from display 1 after the move"
        );
        let mut scheduler = cv_scheduler(period_120);
        for tick in ticks {
            scheduler.observe(SchedulerEvent::Link(tick));
        }
        // The first 240 Hz tick falls within half an old period of the last
        // 120 Hz one and is dropped as a duplicate; the second is adopted.
        assert_eq!(scheduler.config().period, PERIOD_240_HZ);
        let last = moved + PERIOD_240_HZ * 3;
        let now = last + Duration::from_micros(100);
        scheduler.observe(SchedulerEvent::Input {
            at: now,
            received: now,
            pointer: false,
        });
        let Decision::Produce(frame) = scheduler.step(now) else {
            panic!("a frame after the move produces at once");
        };
        assert_eq!(frame.info.period, PERIOD_240_HZ);
        assert_eq!(frame.info.begin, last);
        assert_eq!(
            frame.info.target,
            last + PERIOD_240_HZ,
            "paced on the 240 Hz grid"
        );
        assert_eq!(
            fake.read(|log| log.running.clone()),
            [2],
            "display 1's link stopped; display 2's runs"
        );
    }

    #[test]
    fn a_retarget_pauses_the_ticks_and_the_scheduler_paces_from_the_old_grid() {
        // A window with an animation running is dragged from the 120 Hz
        // panel (display 1) to the 75 Hz display (display 2), which has no
        // source yet. The old link lets go of the sink at once and the new
        // link has only been asked to start, so no tick arrives until its
        // first callback.
        let period_120 = Duration::from_nanos(PERIOD_120_HZ_NS);
        let (fake, registry) = registry_over(FakeCv::default());
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        link.start();
        let mut scheduler = cv_scheduler(period_120);
        scheduler.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
        // Hand the scheduler the ticks that reached the window since the
        // last call.
        let mut seen = 0;
        let mut feed = |scheduler: &mut FrameScheduler| {
            let ticks = sink.ticks();
            for tick in &ticks[seen..] {
                scheduler.observe(SchedulerEvent::Link(*tick));
            }
            seen = ticks.len();
        };
        let v = Instant::now();
        for (n, id) in [(0, 1), (1, 2)] {
            let at = v + period_120 * n;
            fake.context(1).deliver(tick_at(at, period_120));
            feed(&mut scheduler);
            assert!(matches!(scheduler.step(at), Decision::Produce(_)));
            scheduler.observe(SchedulerEvent::Completed {
                published: Some(id),
            });
        }
        let last = v + period_120;
        link.retarget_handle()
            .retarget(2)
            .expect("display 2 gets a link");
        assert_eq!(
            fake.read(|log| log.running.clone()),
            [2],
            "display 2's link was asked to start, display 1's to stop"
        );
        // CoreVideo can still call the old link back: it reaches no one.
        fake.context(1)
            .deliver(tick_at(last + period_120, period_120));
        feed(&mut scheduler);
        assert_eq!(sink.ticks().len(), 2, "the old link ticked the window");
        // With no tick the next frame is paced from the old grid: at the
        // vsync the panel's link would have reported.
        let next = last + period_120;
        assert_eq!(
            scheduler.step(last + Duration::from_millis(1)),
            Decision::WaitUntil(next)
        );
        let Decision::Produce(frame) = scheduler.step(next) else {
            panic!("the animation stalled while no link ticked");
        };
        assert_eq!(
            (frame.info.begin, frame.info.period),
            (last + period_120, period_120),
            "the old grid, extrapolated"
        );
        scheduler.observe(SchedulerEvent::Completed { published: Some(3) });
        assert!(scheduler.wants_link(), "the pause lost the link's demand");
        // The new link's first callback reports a 75 Hz vsync within half
        // an old period of the last 120 Hz tick, which the scheduler drops
        // as that tick's duplicate. Its second re-anchors the scheduler.
        let first = last + Duration::from_millis(3);
        fake.context(2).deliver(tick_at(first, PERIOD_75_HZ_LINK));
        feed(&mut scheduler);
        assert_eq!(scheduler.config().period, period_120);
        let second = first + PERIOD_75_HZ_LINK;
        fake.context(2).deliver(tick_at(second, PERIOD_75_HZ_LINK));
        feed(&mut scheduler);
        assert_eq!(scheduler.config().period, PERIOD_75_HZ_LINK);
        let Decision::Produce(frame) = scheduler.step(second) else {
            panic!("the animation's frame on the new grid");
        };
        assert_eq!(
            (frame.info.begin, frame.info.target),
            (second, second + PERIOD_75_HZ_LINK),
            "paced on the 75 Hz grid"
        );
    }

    #[test]
    fn ticks_from_two_grids_keep_re_anchoring_the_scheduler() {
        // Why a retarget never leaves a sink on two links. The scheduler
        // adopts the grid of every tick it accepts, so a 120 Hz link and a
        // 75 Hz link ticking one window flip its period, and with it its
        // budgets, for as long as both tick.
        let period_120 = Duration::from_nanos(PERIOD_120_HZ_NS);
        let v = Instant::now();
        // How often the period changes over 100 ms of ticks from `grids`,
        // each a (phase, period).
        let changes = |grids: &[(Duration, Duration)]| {
            let mut ticks: Vec<LinkTick> = grids
                .iter()
                .flat_map(|&(phase, period)| {
                    (0..)
                        .map(move |n| tick_at(v + phase + period * n, period))
                        .take_while(|tick| tick.timestamp < v + Duration::from_millis(100))
                })
                .collect();
            ticks.sort_by_key(|tick| tick.timestamp);
            let mut scheduler = cv_scheduler(period_120);
            let mut changes = 0;
            for tick in ticks {
                let before = scheduler.config().period;
                scheduler.observe(SchedulerEvent::Link(tick));
                changes += usize::from(scheduler.config().period != before);
            }
            changes
        };
        let panel = (Duration::ZERO, period_120);
        let external = (Duration::from_millis(5), PERIOD_75_HZ_LINK);
        assert_eq!(changes(&[panel]), 0);
        assert_eq!(changes(&[external]), 1, "one link: one change, to its rate");
        let both = changes(&[panel, external]);
        assert!(
            both >= 4,
            "two links changed the period {both} times in 100 ms"
        );
    }

    #[test]
    fn a_link_reads_its_displays_nominal_period_and_re_reads_it_when_re_pointed() {
        let (fake, registry) = registry_over(FakeCv::with_nominal(&[
            (1, PERIOD_60_HZ),
            (2, PERIOD_240_HZ),
        ]));
        let (_, sink) = recording();
        let first = CvDisplayLink::register(registry, 1, Arc::clone(&sink)).expect("registered");
        assert_eq!(fake.context(1).nominal(), Some(PERIOD_60_HZ));
        drop(first);
        // Display 1's link is parked. Display 2 reuses it, pointed at a
        // faster display, and the link re-reads its nominal period.
        let second = CvDisplayLink::register(registry, 2, sink).expect("registered");
        assert_eq!(
            fake.read(|log| log.created.len()),
            1,
            "the parked link was reused"
        );
        assert_eq!(fake.context(1).nominal(), Some(PERIOD_240_HZ));
        drop(second);
    }

    #[test]
    fn a_callback_without_a_period_uses_its_links_nominal_period() {
        let (fake, registry) = registry_over(FakeCv::with_nominal(&[(1, PERIOD_240_HZ)]));
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        link.start();
        // Neither stamp carries a refresh period.
        fake.context(1)
            .on_callback(&CvTimeStamp::default(), &CvTimeStamp::default());
        let ticks = sink.ticks();
        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks[0].period, PERIOD_240_HZ);
    }

    /// A callback stamp whose `videoRefreshPeriod` is `refresh` units of
    /// 1/120,000,000 s (1,000,000 is 120 Hz, 2,000,000 is 60 Hz).
    fn stamped(refresh: i64) -> CvTimeStamp {
        CvTimeStamp {
            video_time_scale: 120_000_000,
            video_refresh_period: refresh,
            flags: CV_REFRESH_PERIOD_VALID,
            ..CvTimeStamp::default()
        }
    }

    #[test]
    fn a_mode_change_on_the_same_display_updates_the_period_and_the_budgets() {
        // Display 1 goes from 60 to 120 Hz in System Settings. It keeps its
        // id, so no retarget runs and the registry never re-reads the
        // nominal period; the callback's stamps carry the new mode's.
        let period_60 = Duration::from_nanos(16_666_666);
        let period_120 = Duration::from_nanos(PERIOD_120_HZ_NS);
        let (fake, registry) = registry_over(FakeCv::with_nominal(&[(1, PERIOD_60_HZ)]));
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        link.start();
        let context = fake.context(1);
        for _ in 0..2 {
            context.on_callback(&stamped(2_000_000), &stamped(2_000_000));
        }
        fake.set_nominal(1, period_120);
        for _ in 0..4 {
            context.on_callback(&stamped(1_000_000), &stamped(1_000_000));
        }
        assert_eq!(
            context.nominal(),
            Some(period_120),
            "the stamps keep the fallback current"
        );
        // A later callback without a period falls back to the new mode, not
        // to the 60 Hz read when the link was pointed at the display.
        context.on_callback(&CvTimeStamp::default(), &CvTimeStamp::default());
        let ticks = sink.ticks();
        assert!(ticks.iter().all(|tick| tick.native_period == tick.period));
        let periods: Vec<Duration> = ticks.iter().map(|tick| tick.period).collect();
        assert_eq!(periods[..2], [period_60; 2]);
        assert_eq!(periods[2..], [period_120; 5]);
        // The window's scheduler adopts the new period and its budgets. The
        // callbacks here carry no host times, so the ticks are re-timed on a
        // clean grid: 2 at 60 Hz, then 5 at 120 Hz.
        let v = Instant::now();
        let mut at = v;
        let mut scheduler = cv_scheduler(period_60);
        for tick in ticks {
            scheduler.observe(SchedulerEvent::Link(LinkTick {
                timestamp: at,
                target: at + tick.period,
                ..tick
            }));
            at += tick.period;
        }
        assert_eq!(scheduler.config().period, period_120);
        assert_eq!(
            scheduler.budgets(),
            StageBudgets::for_period(period_120, LATCH_RESERVE)
        );
        assert_eq!(
            fake.read(|log| log.created.len()),
            1,
            "no new link, no retarget"
        );
    }

    #[test]
    fn a_stamp_without_the_period_flag_never_replaces_the_nominal_fallback() {
        // An unflagged stamp can hold another mode's stale period fields.
        // Reading them would time its own tick at 60 Hz, and caching them
        // would time every later callback that carries no period at 60 Hz
        // too.
        let period_120 = Duration::from_nanos(PERIOD_120_HZ_NS);
        let (fake, registry) = registry_over(FakeCv::with_nominal(&[(1, PERIOD_240_HZ)]));
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        link.start();
        let context = fake.context(1);
        // A flagged 120 Hz callback replaces the 240 Hz read at registration.
        context.on_callback(&stamped(1_000_000), &stamped(1_000_000));
        assert_eq!(context.nominal(), Some(period_120));
        // Both stamps hold 60 Hz fields with the flag clear, so neither is
        // read: `inOutputTime`'s and `inNow`'s checks are both covered.
        let unflagged = CvTimeStamp {
            flags: 0,
            ..stamped(2_000_000)
        };
        context.on_callback(&unflagged, &unflagged);
        assert_eq!(
            context.nominal(),
            Some(period_120),
            "an unflagged period is not cached"
        );
        // Callbacks without period fields fall back to the last valid one.
        for _ in 0..2 {
            context.on_callback(&CvTimeStamp::default(), &CvTimeStamp::default());
        }
        assert_eq!(context.nominal(), Some(period_120));
        let periods: Vec<Duration> = sink.ticks().iter().map(|tick| tick.period).collect();
        assert_eq!(periods, [period_120; 4]);
    }

    #[test]
    fn a_failed_start_is_retried_by_the_next_sync() {
        // CoreVideo refuses to start display 1's link. The window's source
        // still reports running, so the link thread never asks again.
        let (fake, registry) = registry_over(FakeCv::failing_to_start(&[1]));
        let (first, first_sink) = recording();
        let mut window = CvDisplayLink::register(registry, 1, first_sink).expect("registered");
        window.start();
        assert!(window.is_running());
        window.start();
        assert_eq!(fake.read(|log| log.starts.clone()), [1]);
        assert!(fake.read(|log| log.running.is_empty()), "the start failed");
        // A second window starts on the display: the registry syncs the
        // link, and asks for the start that failed again.
        fake.let_starts_take();
        let (second, second_sink) = recording();
        let mut other = CvDisplayLink::register(registry, 1, second_sink).expect("registered");
        other.start();
        assert_eq!(
            fake.read(|log| log.starts.clone()),
            [1, 1],
            "the failed start was not asked for again"
        );
        assert_eq!(fake.read(|log| log.running.clone()), [1]);
        // Both windows tick: the first one's sink was published all along.
        fake.context(1)
            .deliver(tick_at(Instant::now(), PERIOD_60_HZ));
        assert_eq!((first.ticks().len(), second.ticks().len()), (1, 1));
        // The start took, so later syncs ask for nothing more.
        other.stop();
        other.start();
        assert_eq!(fake.read(|log| log.starts.clone()), [1, 1]);
    }

    #[test]
    fn a_start_that_keeps_failing_is_asked_for_once_per_sync() {
        let (fake, registry) = registry_over(FakeCv::failing_to_start(&[1]));
        let (_, sink) = recording();
        let mut window = CvDisplayLink::register(registry, 1, sink).expect("registered");
        window.start();
        // Each sync that wants the link running asks once; nothing asks in
        // between, and a registration alone syncs nothing.
        let mut others = Vec::new();
        for asked in 2..=4 {
            let (_, sink) = recording();
            let mut other = CvDisplayLink::register(registry, 1, sink).expect("registered");
            assert_eq!(fake.read(|log| log.starts.len()), asked - 1);
            other.start();
            assert_eq!(fake.read(|log| log.starts.len()), asked);
            others.push(other);
        }
        assert!(fake.read(|log| log.running.is_empty()));
        assert!(
            window.is_running() && others.iter().all(VsyncSource::is_running),
            "a refused start leaves each source's own running state alone"
        );
    }

    #[test]
    fn a_stop_after_a_failed_start_leaves_one_start_for_the_next_run() {
        let (fake, registry) = registry_over(FakeCv::failing_to_start(&[1]));
        let (sink, dyn_sink) = recording();
        let mut window = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        window.start();
        // The host stops the window's link (an occlusion) and starts it
        // again: one stop, then one start, which takes this time.
        window.stop();
        assert_eq!(fake.read(|log| log.starts.clone()), [1]);
        fake.let_starts_take();
        window.start();
        assert_eq!(
            fake.read(|log| log.starts.clone()),
            [1, 1],
            "one start for the new run"
        );
        assert_eq!(fake.read(|log| log.running.clone()), [1]);
        fake.context(1)
            .deliver(tick_at(Instant::now(), PERIOD_60_HZ));
        assert_eq!(sink.ticks().len(), 1);
        // Nothing of the failure is left: another window's start asks for
        // no further start of the running link.
        let (_, other_sink) = recording();
        let mut other = CvDisplayLink::register(registry, 1, other_sink).expect("registered");
        other.start();
        assert_eq!(fake.read(|log| log.starts.clone()), [1, 1]);
    }

    #[test]
    fn a_failure_recorded_on_a_reused_link_costs_one_start_and_misses_none() {
        // Starts are made after they are asked for, so CoreVideo's refusal
        // of display 1's start can be recorded after that window left and
        // its link was parked.
        let (fake, registry) = registry_over(FakeCv::default());
        let (_, sink) = recording();
        let mut window = CvDisplayLink::register(registry, 1, sink).expect("registered");
        window.start();
        drop(window);
        fake.context(1).set_start_failed(true);
        // Display 2 reuses the link. Its window's start is asked for once.
        let (sink, dyn_sink) = recording();
        let mut moved = CvDisplayLink::register(registry, 2, dyn_sink).expect("registered");
        assert_eq!(
            fake.read(|log| log.created.len()),
            1,
            "the parked link serves display 2"
        );
        moved.start();
        assert_eq!(
            fake.read(|log| log.starts.clone()),
            [1, 1],
            "one start for the window on display 2"
        );
        assert_eq!(fake.read(|log| log.running.clone()), [1]);
        fake.context(1)
            .deliver(tick_at(Instant::now(), PERIOD_60_HZ));
        assert_eq!(sink.ticks().len(), 1);
        // Recorded while the link already runs for display 2, the stale
        // failure costs one more start request, which a running link
        // answers with `kCVReturnDisplayLinkAlreadyRunning`, and no more.
        fake.context(1).set_start_failed(true);
        let mut others = Vec::new();
        for _ in 0..2 {
            let (_, sink) = recording();
            let mut other = CvDisplayLink::register(registry, 2, sink).expect("registered");
            other.start();
            others.push(other);
        }
        assert_eq!(
            fake.read(|log| log.starts.clone()),
            [1, 1, 1],
            "one extra start, once"
        );
        assert_eq!(fake.read(|log| log.running.clone()), [1]);
        assert!(others.iter().all(VsyncSource::is_running));
    }

    #[test]
    fn a_recorded_refusal_is_asked_for_again_once_by_syncs_made_before_the_retry_runs() {
        // Starts are made on the control thread, after they are asked for,
        // so a display's link can be synced several times between a start
        // that CoreVideo refused and the retry that the first of those
        // syncs posts. Reading the refusal clears it
        // (`SourceContext::take_start_failed`), so only that first sync
        // asks again. Over a control thread of its own: one that runs each
        // start inside the request would rewrite the record before the
        // next sync read it.
        let fake = Arc::new(FakeCv::default());
        let (registry, control) = registry_on_its_own_thread(&fake);
        let (_, sink) = recording();
        let mut window = CvDisplayLink::register(registry, 1, sink).expect("registered");
        window.start();
        requests_ran(control);
        assert_eq!(fake.read(|log| log.starts.clone()), [1]);
        // Hold the control thread: no start asked for from here on runs,
        // and so none rewrites the record, until the job is released. A
        // failed assertion drops `release`, which releases it too.
        let (release, held) = mpsc::channel::<()>();
        control.post(move || {
            let _ = held.recv();
        });
        fake.context(1).set_start_failed(true);
        // Two more windows start on the display: two syncs of its link.
        let mut others = Vec::new();
        for _ in 0..2 {
            let (_, sink) = recording();
            let mut other = CvDisplayLink::register(registry, 1, sink).expect("registered");
            other.start();
            others.push(other);
        }
        assert_eq!(
            fake.read(|log| log.starts.clone()),
            [1],
            "a start ran while the control thread was held"
        );
        release.send(()).expect("the held job is waiting");
        requests_ran(control);
        assert_eq!(
            fake.read(|log| log.starts.clone()),
            [1, 1],
            "the sync that read the refusal asks for one start, and the next for none"
        );
        assert_eq!(fake.read(|log| log.running.clone()), [1]);
        assert!(window.is_running() && others.iter().all(VsyncSource::is_running));
    }

    /// A sink whose tick waits inside the callback until it is released.
    #[derive(Default)]
    struct GatedSink {
        gate: Mutex<Gate>,
        changed: Condvar,
    }

    #[derive(Default)]
    struct Gate {
        entered: bool,
        released: bool,
        ticks: usize,
        /// Ticks inside the sink now.
        inside: usize,
        /// The most ticks that were inside the sink at once.
        most_inside: usize,
    }

    impl LinkSink for GatedSink {
        fn tick(&self, _tick: LinkTick) {
            let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            gate.entered = true;
            gate.inside += 1;
            gate.most_inside = gate.most_inside.max(gate.inside);
            self.changed.notify_all();
            let mut gate = self
                .changed
                .wait_while(gate, |gate| !gate.released)
                .unwrap_or_else(PoisonError::into_inner);
            gate.inside -= 1;
            gate.ticks += 1;
        }
    }

    impl GatedSink {
        /// Wait until a tick is inside the sink.
        fn wait_entered(&self) {
            let gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            let (gate, _) = self
                .changed
                .wait_timeout_while(gate, Duration::from_secs(5), |gate| !gate.entered)
                .unwrap_or_else(PoisonError::into_inner);
            assert!(gate.entered, "no tick reached the sink within 5 s");
        }

        /// Let the tick inside the sink, and any later one, return.
        fn release(&self) {
            self.gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .released = true;
            self.changed.notify_all();
        }

        fn ticks(&self) -> usize {
            self.gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .ticks
        }

        /// The most ticks that were inside the sink at once, read as soon
        /// as two were or `done` is set, and after 5 s at the latest.
        ///
        /// The thread that sets `done` calls [`GatedSink::wake`] next, and
        /// a tick that enters the sink wakes the wait itself, so no outcome
        /// is waited for longer than it takes to happen.
        fn most_inside_once(&self, done: &AtomicBool) -> usize {
            let gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            let (gate, _) = self
                .changed
                .wait_timeout_while(gate, Duration::from_secs(5), |gate| {
                    gate.most_inside < 2 && !done.load(Ordering::SeqCst)
                })
                .unwrap_or_else(PoisonError::into_inner);
            gate.most_inside
        }

        /// Make a [`GatedSink::most_inside_once`] in progress look at its
        /// `done` again.
        ///
        /// The gate is locked first: a wait that has read `done` unset but
        /// does not sleep yet still holds it, so this cannot notify before
        /// that wait can hear it.
        fn wake(&self) {
            drop(self.gate.lock().unwrap_or_else(PoisonError::into_inner));
            self.changed.notify_all();
        }
    }

    #[test]
    fn stop_waits_for_the_tick_in_flight_and_none_follows_it() {
        // CoreVideo's thread is inside the callback, ticking the window's
        // sink, when the link thread stops the registration. The callback
        // holds the context's lock for all of its ticks and `stop` replaces
        // the sinks under it, so `stop` returns only once that tick has,
        // and no tick follows it (`VsyncSource::stop`).
        let (fake, registry) = registry_over(FakeCv::default());
        let sink = Arc::new(GatedSink::default());
        let dyn_sink: Arc<dyn LinkSink> = sink.clone();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        link.start();
        let context = fake.context(1);
        let callback = std::thread::spawn(move || {
            context.on_callback(&stamped(1_000_000), &stamped(1_000_000));
        });
        sink.wait_entered();
        let (returned, stop_returned) = mpsc::channel();
        let stopping = std::thread::spawn(move || {
            link.stop();
            let _ = returned.send(());
            link
        });
        // The stop is inside the registry, which it holds until the tick
        // returns, so the wait cannot miss it. The 50 ms in which it must
        // not return are counted from there. Counted from the spawn, a
        // thread scheduled late would use them up before it had called
        // `stop`, and a stop that waited for no tick would then find the
        // sink released and pass. One that has returned already has
        // waited for none.
        let inside = registry_entered_unless(registry, || stop_returned.try_recv().is_ok());
        assert!(
            inside
                && stop_returned
                    .recv_timeout(Duration::from_millis(50))
                    .is_err(),
            "stop returned while a tick was in flight"
        );
        sink.release();
        stop_returned
            .recv_timeout(Duration::from_secs(5))
            .expect("stop returns once the tick has");
        assert_eq!(sink.ticks(), 1, "the tick in flight finished first");
        callback.join().expect("the callback thread");
        // A callback after the stop reaches no one.
        context.on_callback(&stamped(1_000_000), &stamped(1_000_000));
        assert_eq!(sink.ticks(), 1);
        drop(stopping.join().expect("the stopping thread"));
    }

    /// Wait up to 5 s for `fake` to have created `count` links.
    fn links_created(fake: &FakeCv, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while fake.read(|log| log.created.len()) < count {
            assert!(Instant::now() < deadline, "{count} links within 5 s");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait up to 5 s for another thread to be inside a call on `registry`,
    /// which holds its lock.
    fn registry_entered(registry: &CvRegistry) {
        registry_entered_unless(registry, || false);
    }

    /// Wait up to 5 s for another thread to be inside a call on `registry`,
    /// which holds its lock, or for `over` to hold: the call was made and
    /// has returned. Whether the call is inside the registry.
    ///
    /// A call that waits for a callback holds the registry while it does,
    /// so this finds it there. One that waits for nothing goes through too
    /// fast to be found, and is `over` instead.
    fn registry_entered_unless(registry: &CvRegistry, mut over: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if registry.state.try_lock().is_err() {
                return true;
            }
            if over() {
                return false;
            }
            assert!(
                Instant::now() < deadline,
                "no call was inside the registry within 5 s"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A running window moves from display 1 to display 2 while CoreVideo's
    /// thread for display 1 is inside the callback, ticking the window's
    /// sink. Display 2's link, which already runs for another window when
    /// `destination_runs`, must not reach the sink before display 1's link
    /// has let go of it.
    fn retarget_with_a_tick_in_flight(destination_runs: bool) {
        let (fake, registry) = registry_over(FakeCv::default());
        let sink = Arc::new(GatedSink::default());
        let dyn_sink: Arc<dyn LinkSink> = sink.clone();
        let mut link = CvDisplayLink::register(registry, 1, dyn_sink).expect("registered");
        link.start();
        let other = destination_runs.then(|| {
            let (_, other_sink) = recording();
            let mut other = CvDisplayLink::register(registry, 2, other_sink).expect("registered");
            other.start();
            other
        });
        let at = Instant::now();
        let old = fake.context(1);
        let old_callback = std::thread::spawn(move || old.deliver(tick_at(at, PERIOD_60_HZ)));
        sink.wait_entered();
        let retarget = link.retarget_handle();
        let (moved, retargeted) = mpsc::channel();
        let moving = std::thread::spawn(move || {
            let _ = moved.send(retarget.retarget(2));
        });
        // The retarget is inside the registry and, onto a display with no
        // source, has made display 2's link. It holds the registry until
        // display 1's tick returns, so the wait cannot miss it.
        registry_entered(registry);
        links_created(&fake, 2);
        // It must not return while that tick is in flight. These 50 ms are
        // also all the time that a retarget which made before it broke
        // would have to hand the sink to display 2's link before the
        // callback below. They are counted from inside the retarget for
        // that reason: counted from the spawn, a thread scheduled late
        // would use them up before it got that far.
        assert!(
            retargeted.recv_timeout(Duration::from_millis(50)).is_err(),
            "the retarget returned while display 1's link was ticking the sink"
        );
        // Display 2's link calls back while that tick is in flight. A link
        // that does not have the sink returns from the callback without
        // reaching it; one that has it puts a second tick inside the sink,
        // where it stays until the release below. The wait ends as soon as
        // either has happened, so neither outcome is read off a duration.
        let new = fake.context(2);
        let new_returned = Arc::new(AtomicBool::new(false));
        let new_callback = std::thread::spawn({
            let sink = Arc::clone(&sink);
            let returned = Arc::clone(&new_returned);
            move || {
                new.deliver(tick_at(at, PERIOD_60_HZ));
                returned.store(true, Ordering::SeqCst);
                sink.wake();
            }
        });
        let most_inside = sink.most_inside_once(&new_returned);
        let new_returned = new_returned.load(Ordering::SeqCst);
        sink.release();
        old_callback.join().expect("display 1's callback thread");
        new_callback.join().expect("display 2's callback thread");
        moving.join().expect("the retargeting thread");
        retargeted
            .recv()
            .expect("the retarget returned")
            .expect("display 2 takes the window");
        assert_eq!(
            most_inside, 1,
            "display 2's link ticked the sink while display 1's tick was in flight"
        );
        assert!(
            new_returned,
            "display 2's callback did not return within 5 s"
        );
        assert_eq!(sink.ticks(), 1, "only display 1's tick in flight");
        assert_eq!(fake.read(|log| log.running.clone()), [2]);
        // From here on only display 2's link reaches the window.
        old.deliver(tick_at(at + PERIOD_60_HZ, PERIOD_60_HZ));
        assert_eq!(sink.ticks(), 1, "the old link reaches no one");
        new.deliver(tick_at(at + PERIOD_60_HZ, PERIOD_60_HZ));
        assert_eq!(sink.ticks(), 2);
        drop(other);
        drop(link);
    }

    #[test]
    fn a_retarget_onto_a_display_with_no_source_never_has_two_links_ticking_one_sink() {
        retarget_with_a_tick_in_flight(false);
    }

    #[test]
    fn a_retarget_onto_a_running_link_never_has_two_links_ticking_one_sink() {
        retarget_with_a_tick_in_flight(true);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(
            max_displays: u32,
            active_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
    }

    /// The `CGDirectDisplayID`s of the active displays, the main one first.
    fn active_displays() -> Vec<u32> {
        let mut ids = [0_u32; 16];
        let mut count = 0_u32;
        // SAFETY: `ids` has room for the 16 ids asked for, and `count` is a
        // valid out-pointer.
        let status = unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &raw mut count) };
        assert_eq!(status, 0, "CGGetActiveDisplayList");
        ids[..count as usize].to_vec()
    }

    /// A registry of its own over CoreVideo, so that a hardware test's
    /// links are not the global registry's.
    fn hardware_registry() -> &'static CvRegistry {
        Box::leak(Box::new(CvRegistry::new(Arc::new(CoreVideo))))
    }

    /// Wait for `count` more ticks than `sink` has, and return them all.
    fn ticks_after(sink: &RecordingSink, count: usize) -> Vec<LinkTick> {
        let wanted = sink.ticks().len() + count;
        let ticks = sink.wait_for(wanted, Duration::from_secs(2));
        assert!(
            ticks.len() >= wanted,
            "{} of {wanted} ticks within 2 s",
            ticks.len()
        );
        ticks
    }

    /// The tick period of a window opened on `display` and closed again,
    /// taken from its 8th tick.
    fn period_of_a_window_on(registry: &'static CvRegistry, display: u32) -> Duration {
        let (sink, dyn_sink) = recording();
        let mut link =
            CvDisplayLink::register(registry, display, dyn_sink).expect("a CVDisplayLink");
        link.start();
        let ticks = ticks_after(&sink, 8);
        link.stop();
        ticks[ticks.len() - 1].period
    }

    fn assert_same_rate(actual: Duration, expected: Duration, what: &str) {
        assert!(
            actual.abs_diff(expected) <= expected / 64,
            "{what} ticks at {actual:?}, not at its display's {expected:?}"
        );
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        /// The output's refresh period as measured against the host clock,
        /// in seconds (CVDisplayLink.h:200). It may be 0 for a link that
        /// does not run.
        fn CVDisplayLinkGetActualOutputVideoRefreshPeriod(link: super::CvDisplayLinkRef) -> f64;
    }

    /// The least, the median and the greatest of `values`.
    fn spread<T: Copy + PartialOrd>(mut values: Vec<T>) -> Option<(T, T, T)> {
        values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        Some((*values.first()?, values[values.len() / 2], *values.last()?))
    }

    /// One of a callback's two stamps, (`inNow`, `inOutputTime`).
    type Pick = fn(&(CvTimeStamp, CvTimeStamp)) -> &CvTimeStamp;

    /// The host ns from each callback's stamp to the next callback's, for
    /// the stamp that `pick` takes of the two. A stamp without a valid host
    /// time gives none.
    fn successive_host_ns(stamps: &[(CvTimeStamp, CvTimeStamp)], pick: Pick) -> Vec<u64> {
        stamps
            .windows(2)
            .filter_map(|pair| {
                host_time_ns(pick(&pair[1]))?.checked_sub(host_time_ns(pick(&pair[0]))?)
            })
            .collect()
    }

    /// What `stamps` show of CoreVideo on this Mac.
    ///
    /// First the flags every callback set, and how far after `inNow` each
    /// `inOutputTime` was, in refresh periods. A whole number of periods
    /// means that `inNow` is on the output's grid.
    ///
    /// Then the nominal grid against the measured one. The nominal period
    /// is what a tick carries (`stamp_period`). The measured one is the
    /// host time from one callback's stamp to the next callback's, for both
    /// stamps, and `rateScalar` is CoreVideo's own measure of it: the
    /// device's measured rate over its nominal rate (CVBase.h:319).
    ///
    /// Last, each callback's two stamps as CoreVideo filled them:
    /// `videoRefreshPeriod / videoTimeScale`, the nominal period in seconds
    /// (in ns in brackets when the stamp flags it valid), and `rateScalar`.
    /// Successive callbacks whose stamps agree in all of it share a line.
    fn describe(stamps: &[(CvTimeStamp, CvTimeStamp)]) -> String {
        use std::fmt::Write as _;

        let now_flags = stamps
            .iter()
            .fold(u64::MAX, |all, (now, _)| all & now.flags);
        let output_flags = stamps
            .iter()
            .fold(u64::MAX, |all, (_, output)| all & output.flags);
        let ahead: Vec<f64> = stamps
            .iter()
            .filter_map(|(now, output)| {
                let period = stamp_period(now, output)?;
                let ahead = host_time_ns(output)?.checked_sub(host_time_ns(now)?)?;
                Some(ahead as f64 / period.as_nanos() as f64)
            })
            .collect();
        let least = ahead.iter().copied().fold(f64::INFINITY, f64::min);
        let most = ahead.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut report = format!(
            "{} callbacks: inNow flags {now_flags:#x}, inOutputTime flags {output_flags:#x}, \
             inOutputTime {least:.3} to {most:.3} periods after inNow",
            stamps.len()
        );
        let nominal = stamps
            .iter()
            .filter_map(|(now, output)| stamp_period(now, output))
            .collect();
        let _ = write!(
            report,
            "\n  nominal period (least / median / greatest): {:?}",
            spread::<Duration>(nominal)
        );
        let picks: [(&str, Pick); 2] = [
            ("inNow", |(now, _)| now),
            ("inOutputTime", |(_, output)| output),
        ];
        for (name, pick) in picks {
            let _ = write!(
                report,
                "\n  {name}.hostTime to the next callback's, ns (least / median / greatest): {:?}",
                spread(successive_host_ns(stamps, pick))
            );
            let _ = write!(
                report,
                "\n  {name}.rateScalar (least / median / greatest): {:?}",
                spread(stamps.iter().map(|pair| pick(pair).rate_scalar).collect())
            );
        }
        let stamp = |stamp: &CvTimeStamp| {
            format!(
                "{}/{} s [{:?}] x {:.9}",
                stamp.video_refresh_period,
                stamp.video_time_scale,
                refresh_period(stamp).map(|period| period.as_nanos()),
                stamp.rate_scalar
            )
        };
        let lines: Vec<String> = stamps
            .iter()
            .map(|(now, output)| format!("inNow {}, inOutputTime {}", stamp(now), stamp(output)))
            .collect();
        let mut start = 0;
        for run in lines.chunk_by(|a, b| a == b) {
            let end = start + run.len() - 1;
            let _ = write!(report, "\n  #{start:02} to #{end:02}: {}", run[0]);
            start = end + 1;
        }
        report
    }

    /// Asserts that every callback's stamps name whole frames 1 to 4
    /// periods apart ([`frames_ahead`]; 2 on every callback measured on
    /// macOS 27), which a tick's V(k) is checked against
    /// (`frame_vsync_ns`), and prints how long after its V(k) each callback
    /// woke, in periods (measured on macOS 27: 0.50 to 0.74). A
    /// FrameScheduler on this source therefore enters its slots at V(k)
    /// and lets the tick only re-anchor them (`TickArrival::Late`).
    fn check_frame_gaps(stamps: &[(CvTimeStamp, CvTimeStamp)]) {
        let mut wakes = Vec::with_capacity(stamps.len());
        for (now, output) in stamps {
            let frames = frames_ahead(now, output);
            assert!(
                frames.is_some(),
                "inNow videoTime {} and inOutputTime videoTime {} (scales {} / {}, period {}) \
                 name no whole frame gap of 1 to 4",
                now.video_time,
                output.video_time,
                now.video_time_scale,
                output.video_time_scale,
                output.video_refresh_period
            );
            let (Some(period), Some(now_ns), Some(output_ns)) = (
                stamp_period(now, output),
                host_time_ns(now),
                host_time_ns(output),
            ) else {
                continue;
            };
            let period_ns = u64::try_from(period.as_nanos()).expect("a period in u64 ns");
            let vsync_ns = frame_vsync_ns(output_ns, now_ns, period_ns, frames);
            wakes.push((now_ns as f64 - vsync_ns as f64) / period_ns as f64);
        }
        eprintln!(
            "  wake after V(k), periods (least / greatest over {}): {:.3} / {:.3}",
            wakes.len(),
            wakes.iter().copied().fold(f64::INFINITY, f64::min),
            wakes.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        );
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored on the owner's Mac"]
    fn creating_a_link_for_the_active_displays_succeeds() {
        let (_, sink) = recording();
        assert!(CvDisplayLink::new(0, sink).is_ok());
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored on the owner's Mac"]
    fn a_display_corevideo_does_not_know_gets_no_link() {
        let registry = hardware_registry();
        let (_, sink) = recording();
        let refused = CvDisplayLink::register(registry, 0xDEAD_BEEF, sink).err();
        assert!(
            matches!(refused, Some(LinkError::CreateFailed(status)) if status != 0),
            "{refused:?}"
        );
        assert_eq!(registry.sources(), (0, 0));
        // The failed creation kept its context for the next one, which
        // works: the link it gave up was released with no callback set.
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 0, dyn_sink).expect("a CVDisplayLink");
        assert_eq!(registry.contexts_allocated(), 1);
        link.start();
        ticks_after(&sink, 2);
    }

    #[test]
    #[ignore = "needs an awake display, and a second one for the display move; run with --ignored --nocapture on the owner's Mac"]
    fn a_parked_link_serves_a_window_on_another_display() {
        let displays = active_displays();
        assert!(!displays.is_empty(), "no active display in this session");
        // Each display's own period, from a link made for it and never
        // pointed anywhere else.
        let own: Vec<Duration> = displays
            .iter()
            .map(|&display| period_of_a_window_on(hardware_registry(), display))
            .collect();
        eprintln!("active displays {displays:?} tick at {own:?}");
        let registry = hardware_registry();
        // W1 opens on the first display and closes, which parks its link.
        // The next window there reuses it.
        for window in ["a window", "the next window"] {
            let period = period_of_a_window_on(registry, displays[0]);
            assert_same_rate(period, own[0], window);
            assert_eq!(registry.sources(), (0, 1));
        }
        let Some(&second) = displays.get(1) else {
            eprintln!(
                "SKIPPED the display move: one active display. Attach a second display and \
                 run this test again."
            );
            return;
        };
        // W2 opens on the second display. The parked link is pointed at it,
        // or, if CoreVideo refuses, a new link is made: either way W2 gets
        // a link, which ticks at the second display's rate.
        let (sink, dyn_sink) = recording();
        let mut window = CvDisplayLink::register(registry, second, dyn_sink)
            .expect("a window on the second display gets a link");
        let (in_use, parked) = registry.sources();
        assert_eq!(in_use, 1);
        eprintln!(
            "the link parked on display {} {} display {second}",
            displays[0],
            if parked == 0 {
                "was pointed at"
            } else {
                "refused, so a new link serves,"
            }
        );
        window.start();
        let ticks = ticks_after(&sink, 8);
        assert_same_rate(
            ticks[ticks.len() - 1].period,
            own[1],
            "a window on the second display",
        );
        // The window moves back to the first display while it runs.
        window
            .retarget_handle()
            .retarget(displays[0])
            .expect("the registration follows its window back");
        let ticks = ticks_after(&sink, 8);
        assert_same_rate(
            ticks[ticks.len() - 1].period,
            own[0],
            "the window, moved back to the first display,",
        );
        drop(window);
        let (in_use, parked) = registry.sources();
        assert_eq!(in_use, 0);
        assert!(parked <= 2, "{parked} links parked for 2 displays");
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored on the owner's Mac"]
    fn start_and_stop_requests_run_on_the_control_thread() {
        // CVDisplayLinkStop can hold its caller until the display link's
        // thread next wakes. Measured on macOS 27 at 120 Hz, under load: up
        // to 50 of 1000 stops of a ticking link took over 1 ms, the slowest
        // 7.4 ms, and many returned one period after the last callback. The
        // link thread starts and stops links with its registry locked, so
        // such a wait would stall every window's armed deadlines and
        // `LinkHandle` calls for most of a frame, and on the link run loop
        // it would delay the view links' ticks. The calls therefore go to
        // the control thread.
        let registry = hardware_registry();
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 0, dyn_sink).expect("a CVDisplayLink");
        // Hold the control thread: nothing posted after this job runs
        // until it is released.
        let (release, held) = mpsc::channel::<()>();
        CvControl::global().post(move || {
            let _ = held.recv_timeout(Duration::from_secs(2));
        });
        link.start();
        link.stop();
        link.start();
        // The requests returned while the control thread was held, so none
        // of them called CoreVideo on this thread: no tick can arrive yet.
        assert!(
            sink.wait_for(1, Duration::from_millis(100)).is_empty(),
            "the link started on the caller's thread"
        );
        release.send(()).expect("the held job is waiting");
        // They then run in the order made, which ends started.
        ticks_after(&sink, 2);
        // Nor do they wait for the link run loop: with it held, a start
        // still reaches CoreVideo and the link ticks.
        link.stop();
        cv_requests_ran();
        let (release, held) = mpsc::channel::<()>();
        LinkRunLoop::global().perform(move || {
            let _ = held.recv_timeout(Duration::from_secs(2));
        });
        let wanted = sink.ticks().len() + 2;
        link.start();
        // The ticks have 1.5 s of the 2 s that the run loop is held for at
        // the most, so a first callback that is slow on a loaded machine
        // is not read as a start that waited for the run loop. The wait
        // ends with the second tick.
        let ticks = sink.wait_for(wanted, Duration::from_millis(1500)).len();
        release.send(()).expect("the held job is waiting");
        assert!(
            ticks >= wanted,
            "{ticks} of {wanted} ticks while the link run loop was held: the start waited for it"
        );
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored on the owner's Mac"]
    fn a_displays_first_link_is_made_while_a_call_on_another_link_holds_the_lock() {
        // `LINK_CALLS` is held for the whole of a `CVDisplayLinkStop`,
        // which can take most of a display period. A display's first link
        // is made, and its nominal period read, without that lock, since no
        // other thread can reach the link yet. This thread holds the lock
        // here, in the stop's place.
        let registry = hardware_registry();
        let calls = super::lock(&super::LINK_CALLS);
        let (registered, opened) = mpsc::channel();
        std::thread::spawn(move || {
            let (_, sink) = recording();
            let _ = registered.send(CvDisplayLink::register(registry, 0, sink));
        });
        let opened = opened.recv_timeout(Duration::from_secs(2));
        drop(calls);
        let link = opened
            .expect("a display's first link waited 2 s for the lock on calls to pooled links")
            .expect("a CVDisplayLink");
        let context = registry.context_of(link.id).expect("registered");
        assert!(
            context.nominal().is_some(),
            "the new link's nominal period was not read"
        );
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored on the owner's Mac"]
    fn a_stopped_link_takes_no_callbacks() {
        // Start and stop requests reach CoreVideo in the order they were
        // made, so the link ends in the state last asked for. An idle
        // window's link is stopped: CoreVideo makes no callbacks at all,
        // not only none that tick.
        let registry = hardware_registry();
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 0, dyn_sink).expect("a CVDisplayLink");
        let context = registry.context_of(link.id).expect("registered");
        link.start();
        ticks_after(&sink, 2);
        // Back-to-back requests that end stopped.
        link.stop();
        link.start();
        link.stop();
        cv_requests_ran();
        // A callback that was running when the link stopped may still be
        // on its way: give it two refreshes at 60 Hz.
        std::thread::sleep(Duration::from_millis(34));
        let idle = context.callbacks();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(context.callbacks(), idle, "a stopped link was called back");
        // And back-to-back requests that end started.
        link.start();
        link.stop();
        link.start();
        ticks_after(&sink, 2);
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored on the owner's Mac"]
    fn corevideo_records_a_refused_start_and_not_a_repeated_one() {
        // A link with no output callback is the one start CVDisplayLink.h
        // documents a refusal for (`kCVReturnDisplayLinkCallbacksNotSet`).
        // The registry never makes such a link; it stands in here for the
        // refusals the header does not document.
        let bare = CvLinkPtr(CoreVideo::new_link(0).expect("a CVDisplayLink"));
        let context: &'static SourceContext = Box::leak(Box::new(SourceContext::new()));
        CoreVideo.start(bare, context);
        assert!(
            context.take_start_failed(),
            "a refused start was not recorded"
        );
        CoreVideo.stop(bare);
        // SAFETY: no callback was ever installed, so CoreVideo never calls
        // into this link: release the reference `new_link` returned.
        unsafe { super::CVDisplayLinkRelease(bare.0) };
        // A link of the registry's starts, which is no failure.
        let registry = hardware_registry();
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::register(registry, 0, dyn_sink).expect("a CVDisplayLink");
        let context = registry.context_of(link.id).expect("registered");
        link.start();
        ticks_after(&sink, 2);
        assert!(!context.take_start_failed(), "a start that took");
        // A stale record on the running link: the registry asks for one
        // more start, and CoreVideo's answer that the link already runs
        // (`kCVReturnDisplayLinkAlreadyRunning`) is no failure either.
        context.set_start_failed(true);
        let (_, other_sink) = recording();
        let mut other = CvDisplayLink::register(registry, 0, other_sink).expect("registered");
        other.start();
        cv_requests_ran();
        assert!(
            !context.take_start_failed(),
            "a start of a running link was recorded as refused"
        );
        ticks_after(&sink, 2);
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored --nocapture on the owner's Mac"]
    fn an_active_link_ticks_at_a_display_rate() {
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::new(0, dyn_sink).expect("a CVDisplayLink");
        link.start();
        let ticks = sink.wait_for(4, Duration::from_millis(500));
        link.stop();
        assert!(ticks.len() >= 4, "{} ticks in 500 ms", ticks.len());
        for pair in ticks.windows(2) {
            assert!(pair[1].timestamp > pair[0].timestamp);
        }
        let period = ticks[0].period;
        assert!(
            period >= crate::vsync::MIN_PERIOD && period <= Duration::from_millis(34),
            "{period:?}"
        );
        // A mode change on the same display reaches the scheduler only
        // through the stamps' refresh period, so every callback must carry
        // one flagged valid. If this fails, refresh the fallback from
        // `CVDisplayLinkGetNominalOutputVideoRefreshPeriod` instead.
        let context = link
            .registry
            .context_of(link.id)
            .expect("the link is registered");
        let stamps = context.stamps();
        assert!(!stamps.is_empty(), "the callbacks that ticked left stamps");
        eprintln!("{}", describe(&stamps));
        for (now, output) in &stamps {
            assert!(
                stamp_period(now, output).is_some(),
                "a callback carried no refresh period flagged valid: inNow flags {:#x}, \
                 inOutputTime flags {:#x}",
                now.flags,
                output.flags
            );
        }
        check_frame_gaps(&stamps);
        drop(link);
        // A tick's period is the stamps' nominal period. Print it for each
        // attached display beside what was measured: the host time between
        // successive stamps, the stamps' `rateScalar`, and CoreVideo's own
        // measured period, which it reports only while the link runs.
        // Measured on macOS 27 (the 120 Hz panel): every stamp carried
        // 199999/24000000 s (8,333,291 ns), and what CoreVideo measured
        // beside it differed between runs. In some it reported the nominal
        // grid as the measured one: a `rateScalar` of exactly 1, and a
        // measured period and successive output times on the nominal
        // period. In others its measured grid was about 8 ppm longer than
        // the nominal one, some 60 to 70 ns per period at 120 Hz:
        // `rateScalar` left 1 within a few callbacks and settled about that
        // far above it, the measured period was longer by as much, and the
        // median distance between successive output times was longer than
        // the nominal period too. The printout has each run's values.
        const CALLBACKS: usize = 64;
        for display in active_displays() {
            let registry = hardware_registry();
            let (sink, dyn_sink) = recording();
            let mut link =
                CvDisplayLink::register(registry, display, dyn_sink).expect("a CVDisplayLink");
            let raw = registry.link_of(link.id).expect("registered");
            let context = registry.context_of(link.id).expect("registered");
            link.start();
            let ticks = sink.wait_for(CALLBACKS, Duration::from_secs(3));
            let actual = {
                let _calls = super::lock(&super::LINK_CALLS);
                // SAFETY: a valid link, never released; the call only reads
                // it, with no other call on a link in progress.
                unsafe { CVDisplayLinkGetActualOutputVideoRefreshPeriod(raw.0) }
            };
            let link_nominal = CoreVideo.nominal_period(raw);
            link.stop();
            assert!(
                ticks.len() >= CALLBACKS,
                "display {display}: {} of {CALLBACKS} ticks within 3 s",
                ticks.len()
            );
            let stamps = context.stamps();
            let stamps = &stamps[..CALLBACKS.min(stamps.len())];
            check_frame_gaps(stamps);
            eprintln!(
                "display {display}: CVDisplayLinkGetActualOutputVideoRefreshPeriod {actual:.12} s, \
                 CVDisplayLinkGetNominalOutputVideoRefreshPeriod {link_nominal:?}\n{}",
                describe(stamps)
            );
            // The nominal period names the measured grid's rate: the median
            // distance between successive output times is within 1/64 of it.
            let (_, measured, _) = spread(successive_host_ns(stamps, |(_, output)| output))
                .expect("successive callbacks carried valid output times");
            assert_same_rate(
                ticks[CALLBACKS - 1].period,
                Duration::from_nanos(measured),
                &format!("display {display}, measured at {measured} ns between outputs,"),
            );
        }
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored on the owner's Mac"]
    fn dropping_the_cv_link_releases_the_sink() {
        let (sink, dyn_sink) = recording();
        let mut link = CvDisplayLink::new(0, dyn_sink).expect("a CVDisplayLink");
        link.start();
        assert!(
            !sink.wait_for(1, Duration::from_millis(500)).is_empty(),
            "the link ticked"
        );
        drop(link);
        // The registration is removed under the callback's lock, so no
        // callback holds the sink once the drop returns.
        assert_eq!(Arc::strong_count(&sink), 1, "the sink is freed at once");
    }

    /// This process's thread count: `ps -M` prints a header, then one line
    /// per thread (checked on Darwin 27.0.0: a 6-thread process printed 7
    /// lines).
    fn thread_count() -> usize {
        let out = std::process::Command::new("ps")
            .args(["-M", "-p", &std::process::id().to_string()])
            .output()
            .expect("ps runs");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .count()
            .saturating_sub(1)
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored --test-threads=1 on the owner's Mac"]
    fn window_cycles_keep_one_link_and_no_extra_threads() {
        // One forced-CV window = one registration created, started, ticked
        // and dropped. The windows share display 0's link, which is parked,
        // not released, between them. Whether a parked CVDisplayLink keeps
        // its CoreVideo thread is not documented; this measures the growth.
        let cycle = || {
            let (sink, dyn_sink) = recording();
            let mut link = CvDisplayLink::new(0, dyn_sink).expect("a CVDisplayLink");
            link.start();
            assert!(
                !sink.wait_for(1, Duration::from_millis(500)).is_empty(),
                "the link ticked"
            );
            drop(link);
        };
        cycle();
        let after_one = thread_count();
        // At least the main thread: 0 means `ps -M` printed no thread lines.
        assert!(after_one >= 1, "ps -M reported {after_one} threads");
        for _ in 1..50 {
            cycle();
        }
        let after_fifty = thread_count();
        // Run with `--test-threads=1`, so no other test's link runs
        // alongside; the slack covers CoreVideo's own worker threads
        // coming and going.
        assert!(
            after_fifty < after_one + 10,
            "{after_one} threads after 1 window, {after_fifty} after 50: \
             window cycles on one display add threads"
        );
        assert_eq!(
            CvRegistry::global().sources(),
            (0, 1),
            "every window used display 0's one link, now parked"
        );
    }

    #[test]
    #[ignore = "needs an awake display; run with --ignored --nocapture --test-threads=1 on the owner's Mac"]
    fn parked_links_keep_no_thread_each() {
        // What a parked link costs beyond its memory. Each registry here
        // makes a link of its own, so `LINKS` registries leave `LINKS`
        // links parked, as that many displays whose links refuse each other
        // would. Whether a stopped, parked CVDisplayLink keeps a CoreVideo
        // thread is not documented; this measures it. If each kept one,
        // `MAX_LINKS` would be the bound on those threads too. Measured on
        // macOS 27: the thread count is the same with 1 and with 9 parked
        // links, while 8 links left running added 8 threads. The printout
        // has each run's counts.
        const LINKS: usize = 8;
        let park_a_link = || {
            let registry = hardware_registry();
            let (sink, dyn_sink) = recording();
            let mut link = CvDisplayLink::register(registry, 0, dyn_sink).expect("a CVDisplayLink");
            link.start();
            assert!(
                !sink.wait_for(1, Duration::from_millis(500)).is_empty(),
                "the link ticked"
            );
            drop(link);
            assert_eq!(registry.sources(), (0, 1));
        };
        // The first link brings up whatever the process keeps for good.
        // Its stop has reached CoreVideo before the count, and its thread
        // has 250 ms more to leave. A count that still includes that
        // thread is one too high, which loosens the check below by a
        // thread and cannot fail it.
        park_a_link();
        cv_requests_ran();
        std::thread::sleep(Duration::from_millis(250));
        let one_parked = thread_count();
        assert!(one_parked >= 1, "ps -M reported {one_parked} threads");
        for _ in 0..LINKS {
            park_a_link();
        }
        // Every stop has reached CoreVideo, which does not say that a
        // stopped link's thread is gone by the time its stop returns. The
        // count is taken again until it shows fewer new threads than new
        // links, for 5 s at the most, so a thread that is slow to leave on
        // a loaded machine is not read as one that a parked link keeps.
        cv_requests_ran();
        let deadline = Instant::now() + Duration::from_secs(5);
        let all_parked = loop {
            let count = thread_count();
            if count < one_parked + LINKS || Instant::now() >= deadline {
                break count;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        eprintln!(
            "{one_parked} threads with 1 parked link, {all_parked} with {} parked links",
            LINKS + 1
        );
        // Run with `--test-threads=1`, so no other test's threads come and
        // go. Fewer new threads than new links: a parked link keeps none.
        assert!(
            all_parked < one_parked + LINKS,
            "{one_parked} threads with 1 parked link, {all_parked} with {}: \
             each parked link keeps a thread",
            LINKS + 1
        );
    }

    // Scripted stamps in this machine's host ticks.

    /// Host ticks per second, and the 120 Hz panel's period in host ticks
    /// (199 999 at 24 MHz, as the stamps measured on macOS 27).
    fn tick_rate() -> (i32, u64) {
        let per_sec =
            1_000_000_000_000_000_000_u128 / u128::from(mach_ticks_to_host_ns(1_000_000_000));
        let per_sec = u64::try_from(per_sec).unwrap();
        (
            i32::try_from(per_sec).unwrap(),
            per_sec * 199_999 / 24_000_000,
        )
    }

    /// A callback's stamps: the output at `out` host ticks; `inNow` stamped
    /// `phase` periods after the vsync two periods before the output, and
    /// naming the frame `gap` periods before the output's.
    fn cv_stamps(out: u64, phase: f64, gap: i64) -> (CvTimeStamp, CvTimeStamp) {
        let (scale, p) = tick_rate();
        let flags = CV_VIDEO_TIME_VALID | CV_HOST_TIME_VALID | CV_REFRESH_PERIOD_VALID;
        let stamp = |host: u64, video: i64| CvTimeStamp {
            video_time_scale: scale,
            video_time: video,
            host_time: host,
            video_refresh_period: i64::try_from(p).unwrap(),
            flags,
            ..CvTimeStamp::default()
        };
        let out_video = i64::try_from(out).unwrap();
        let wake = (out as f64 - 2.0 * p as f64 + phase * p as f64) as u64;
        (
            stamp(wake, out_video - gap * i64::try_from(p).unwrap()),
            stamp(out, out_video),
        )
    }

    /// The tick the grid floor alone gives for these stamps.
    fn floor_tick(clock: &HostClock, now: &CvTimeStamp, output: &CvTimeStamp) -> LinkTick {
        let period = refresh_period(output).unwrap();
        let period_ns = u64::try_from(period.as_nanos()).unwrap();
        let at = clock.to_instant(latest_vsync_ns(
            host_time_ns(output).unwrap(),
            host_time_ns(now).unwrap(),
            period_ns,
        ));
        LinkTick {
            timestamp: at,
            target: at + period,
            period,
            native_period: period,
        }
    }

    /// The output minus `n` periods, as an `Instant`.
    fn before_output(clock: &HostClock, output: &CvTimeStamp, n: u64) -> Instant {
        let period_ns = u64::try_from(refresh_period(output).unwrap().as_nanos()).unwrap();
        clock.to_instant(host_time_ns(output).unwrap() - n * period_ns)
    }

    /// Every callback measured on macOS 27 woke 0.50 to 0.74 T after the
    /// output's vsync minus 2 T, with a videoTime gap of exactly 2: the
    /// named frame is the grid floor's, bit for bit.
    #[test]
    fn the_named_frame_is_the_grid_floor_on_every_measured_wake() {
        let clock = HostClock::from_pair(Instant::now(), 0);
        let (_, p) = tick_rate();
        let out = 1_000 * p;
        for step in 0..=245 {
            let phase = 0.5 + f64::from(step) * 0.001;
            let (now, output) = cv_stamps(out, phase, 2);
            let tick = tick_from_cv(&clock, &now, &output, DEFAULT_PERIOD);
            assert_eq!(tick, floor_tick(&clock, &now, &output), "phase {phase}");
            assert_eq!(
                tick.timestamp,
                before_output(&clock, &output, 2),
                "phase {phase}"
            );
        }
    }

    /// A wake the OS delayed past the next vsync is stamped where it woke
    /// and names the frame it woke in (gap 1), as does the floor: the label
    /// cannot keep the callback's own frame. The next callback repeats it,
    /// and the scheduler drops that duplicate at no cost on a late link
    /// (the scheduler's `a_late_wake_labelled_with_the_next_vsync_moves_no_start`).
    #[test]
    fn a_late_wake_is_labelled_by_the_vsync_it_woke_after() {
        let clock = HostClock::from_pair(Instant::now(), 0);
        let (_, p) = tick_rate();
        let out = 1_000 * p;
        for phase in [1.004, 1.1, 1.25, 1.65] {
            let (now, output) = cv_stamps(out, phase, 1);
            let tick = tick_from_cv(&clock, &now, &output, DEFAULT_PERIOD);
            assert_eq!(tick, floor_tick(&clock, &now, &output), "phase {phase}");
            assert_eq!(
                tick.timestamp,
                before_output(&clock, &output, 1),
                "phase {phase}"
            );
        }
    }

    /// A wake 42 µs before the next vsync, as one starved callback measured
    /// on macOS 27: the floor's 50 µs snap reports that vsync, after the
    /// callback, and the next callback repeats it. `inNow.videoTime` names
    /// the frame the wake fell in, and the tick reports that one.
    #[test]
    fn a_wake_just_before_a_vsync_reports_the_frame_its_video_time_names() {
        let clock = HostClock::from_pair(Instant::now(), 0);
        let (_, p) = tick_rate();
        let out = 1_000 * p;
        for phase in [0.995, 0.9945, 0.999] {
            let (now, output) = cv_stamps(out, phase, 2);
            assert_eq!(
                floor_tick(&clock, &now, &output).timestamp,
                before_output(&clock, &output, 1),
                "phase {phase}: the floor snaps forward"
            );
            let tick = tick_from_cv(&clock, &now, &output, DEFAULT_PERIOD);
            assert_eq!(
                tick.timestamp,
                before_output(&clock, &output, 2),
                "phase {phase}"
            );
            assert_eq!(tick.target, tick.timestamp + tick.period);
        }
    }

    /// Stamps that do not name a frame exactly, or name one other than the
    /// floor's vsync or the one before it, leave the label on the floor.
    /// The first stamps below are the snap edge's (a wake 0.995 T in,
    /// naming the frame 2 periods back) with one thing wrong, so a check
    /// that let one through would move its label a period back.
    #[test]
    fn without_a_believable_video_time_the_label_is_the_grid_floor() {
        let clock = HostClock::from_pair(Instant::now(), 0);
        let (_, p) = tick_rate();
        let out = 1_000 * p;
        let (now, output) = cv_stamps(out, 0.995, 2);
        assert_eq!(frames_ahead(&now, &output), Some(2));
        let mut cases = Vec::new();
        let mut unflagged = now;
        unflagged.flags &= !CV_VIDEO_TIME_VALID;
        cases.push(("inNow's videoTime not flagged", unflagged, output, None));
        let mut unflagged = output;
        unflagged.flags &= !CV_VIDEO_TIME_VALID;
        cases.push(("the output's videoTime not flagged", now, unflagged, None));
        let mut no_period = output;
        no_period.flags &= !CV_REFRESH_PERIOD_VALID;
        cases.push(("output period not flagged", now, no_period, None));
        let mut zero_period = output;
        zero_period.video_refresh_period = 0;
        cases.push(("a zero output period", now, zero_period, None));
        let mut rescaled = now;
        rescaled.video_time_scale += 1;
        cases.push(("scales differ", rescaled, output, None));
        let (mut unscaled_now, mut unscaled) = (now, output);
        unscaled_now.video_time_scale = 0;
        unscaled.video_time_scale = 0;
        cases.push(("no time scale", unscaled_now, unscaled, None));
        // One unit over 2 periods, which a truncating division reads as 2.
        let mut fractional = now;
        fractional.video_time -= 1;
        cases.push(("not a whole number of periods", fractional, output, None));
        for gap in [0, -4, 5] {
            let (now, output) = cv_stamps(out, 0.995, gap);
            cases.push(("gap outside 1 to 4", now, output, None));
        }
        // Believable gaps that put the named frame off the floor's vsync or
        // the one before it: 3 periods back (a period too old), and 1 period
        // back for a wake 0.7 T in (after the callback).
        let (now, output) = cv_stamps(out, 0.995, 3);
        cases.push(("named a period too old", now, output, Some(3)));
        let (now, output) = cv_stamps(out, 0.7, 1);
        cases.push(("named after the callback", now, output, Some(1)));
        for (name, now, output, frames) in cases {
            assert_eq!(frames_ahead(&now, &output), frames, "{name}");
            let tick = tick_from_cv(&clock, &now, &output, DEFAULT_PERIOD);
            let period_ns = u64::try_from(tick.period.as_nanos()).unwrap();
            let floor = clock.to_instant(latest_vsync_ns(
                host_time_ns(&output).unwrap(),
                host_time_ns(&now).unwrap(),
                period_ns,
            ));
            assert_eq!(tick.timestamp, floor, "{name}");
        }
    }
}

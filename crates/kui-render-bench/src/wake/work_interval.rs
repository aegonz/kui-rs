//! An audio work interval on the run thread.
//!
//! Bench use only: it ships only if a window run shows it beats the
//! time-constraint policy by more than 0.15 ms p99 and the owner accepts an
//! audio-labelled call.
//!
//! `AudioWorkIntervalCreate` (AudioToolbox, linked by this crate only)
//! makes a workgroup interval on the Mach absolute clock; the run thread,
//! already under the time-constraint policy ([`super::time_constraint`]),
//! joins it, and each frame is one interval: `os_workgroup_interval_start`
//! as the paced wait returns, starting at the frame's slot, and
//! `os_workgroup_interval_finish` after the frame's work. The deadline is
//! the slot plus `--work-interval-deadline-us` (by default 2 ms, the
//! time-constraint policy's constraint). Dropping it leaves the workgroup
//! and releases it, on the thread that joined.

use std::ffi::{c_char, c_int, c_void};
use std::marker::PhantomData;
use std::time::Duration;

use super::time_constraint;

/// `OS_CLOCK_MACH_ABSOLUTE_TIME` (`<os/clock.h>`).
const OS_CLOCK_MACH_ABSOLUTE_TIME: u32 = 32;

/// `os_workgroup_join_token_s` (`<os/workgroup_base.h>`, 64-bit).
#[repr(C)]
struct JoinToken {
    sig: u32,
    opaque: [u8; 36],
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioWorkIntervalCreate(name: *const c_char, clock: u32, attr: *mut c_void) -> *mut c_void;
}

// libdispatch, part of libSystem.
unsafe extern "C" {
    fn os_workgroup_join(wg: *mut c_void, token: *mut JoinToken) -> c_int;
    fn os_workgroup_leave(wg: *mut c_void, token: *mut JoinToken);
    fn os_workgroup_interval_start(
        wg: *mut c_void,
        start: u64,
        deadline: u64,
        data: *mut c_void,
    ) -> c_int;
    fn os_workgroup_interval_finish(wg: *mut c_void, data: *mut c_void) -> c_int;
    fn os_release(object: *mut c_void);
    fn mach_absolute_time() -> u64;
}

/// A work interval the calling thread has joined.
pub struct WorkInterval {
    wg: *mut c_void,
    /// Boxed so its address holds from the join to the leave.
    token: Box<JoinToken>,
    /// The deadline after each start, in Mach units.
    deadline: u64,
    /// Mach units per second, to move a start back to its slot.
    per_second: u64,
    /// Starts and finishes that returned an error.
    pub errors: u64,
    /// An interval was started and not yet finished.
    open: bool,
    _thread: PhantomData<*const ()>,
}

impl WorkInterval {
    /// Create the interval and join it from the calling thread, each
    /// frame's deadline `deadline` after its start.
    pub fn join(deadline: Duration) -> Result<Self, String> {
        // SAFETY: the name is a NUL-terminated literal, the clock id is the
        // header's, and the attribute is null, as the header requires. The
        // returned object is retained for us and released in `Drop`.
        let wg = unsafe {
            AudioWorkIntervalCreate(
                c"kui-render-bench frame".as_ptr(),
                OS_CLOCK_MACH_ABSOLUTE_TIME,
                std::ptr::null_mut(),
            )
        };
        if wg.is_null() {
            return Err("AudioWorkIntervalCreate returned null".to_owned());
        }
        let mut token = Box::new(JoinToken {
            sig: 0,
            opaque: [0; 36],
        });
        // SAFETY: `wg` is the live workgroup just created and `token` a
        // writable join token that outlives the join.
        let status = unsafe { os_workgroup_join(wg, &raw mut *token) };
        if status != 0 {
            // SAFETY: releases the reference `AudioWorkIntervalCreate` gave.
            unsafe { os_release(wg) };
            return Err(format!("os_workgroup_join failed: {status}"));
        }
        // The token's fields are the system's to write and read; this reads
        // them once so they are not dead to the compiler.
        let _ = (token.sig, token.opaque);
        Ok(Self {
            wg,
            token,
            deadline: time_constraint::ticks(deadline),
            per_second: time_constraint::ticks(Duration::from_secs(1)),
            errors: 0,
            open: false,
            _thread: PhantomData,
        })
    }

    /// Start a frame's interval at its slot, `late` ago.
    pub fn start(&mut self, late: Duration) {
        // SAFETY: reads the Mach clock; no arguments.
        let now = unsafe { mach_absolute_time() };
        let back = late.as_nanos() * u128::from(self.per_second) / 1_000_000_000;
        let start = now.saturating_sub(u64::try_from(back).unwrap_or(u64::MAX));
        // SAFETY: `wg` is the joined workgroup interval; the start is the
        // slot (not after now) and the deadline after it; no interval data
        // (null).
        let status = unsafe {
            os_workgroup_interval_start(
                self.wg,
                start,
                start.saturating_add(self.deadline),
                std::ptr::null_mut(),
            )
        };
        self.open = status == 0;
        self.errors += u64::from(status != 0);
    }

    /// Finish the interval [`Self::start`] began.
    pub fn finish(&mut self) {
        if !std::mem::take(&mut self.open) {
            return;
        }
        // SAFETY: `wg` is the joined workgroup interval with one started.
        let status = unsafe { os_workgroup_interval_finish(self.wg, std::ptr::null_mut()) };
        self.errors += u64::from(status != 0);
    }
}

impl Drop for WorkInterval {
    fn drop(&mut self) {
        self.finish();
        // SAFETY: the thread that joined leaves with its own token (the
        // type is not `Send`), then the creation reference is released.
        unsafe {
            os_workgroup_leave(self.wg, &raw mut *self.token);
            os_release(self.wg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wake::cpu::Qos;

    /// Under the time-constraint policy the thread joins, runs intervals
    /// without errors, leaves, and its policy comes back.
    #[test]
    fn a_thread_joins_runs_intervals_and_is_restored() {
        std::thread::spawn(|| {
            Qos::UserInteractive.set_self().expect("class");
            let mut policy =
                time_constraint::apply(Duration::from_nanos(8_333_333)).expect("time-constraint");
            let mut interval = WorkInterval::join(time_constraint::CONSTRAINT).expect("join");
            for _ in 0..5 {
                interval.start(Duration::from_micros(30));
                std::hint::black_box((0..100_000_u64).sum::<u64>());
                interval.finish();
            }
            assert_eq!(interval.errors, 0);
            drop(interval);
            assert!(policy.restore().expect("restore").policy);
            assert_eq!(time_constraint::current(), Ok(None));
        })
        .join()
        .expect("interval thread");
    }
}

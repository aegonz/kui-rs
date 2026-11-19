//! The time-constraint (real-time) scheduling policy on the run thread,
//! set for one run and put back after it. Bench use only: whether the
//! product ships it is decided after the quiet run.
//!
//! `thread_policy_set(THREAD_TIME_CONSTRAINT_POLICY)` with the paced
//! period, [`COMPUTATION`] and [`CONSTRAINT`], in Mach absolute time units.
//!
//! Putting the thread back: [`Applied::restore`] sets the earlier policy
//! (timeshare, or the thread's earlier time-constraint policy) and reads
//! it back. The class does not come back. Setting the policy takes the
//! thread out of QoS (the kernel's tier reads 0, unspecified), and the
//! kernel then refuses `pthread_set_qos_class_self_np` on that thread with
//! `EPERM`, under the policy and after the timeshare one is back (macOS
//! 27.2, tested here). The thread keeps timeshare at the legacy default
//! priority for the rest of its life. [`Restored`] reports both; a
//! process that takes the policy on its main thread runs its later work
//! without a class.
//!
//! [`Applied::reads_back`] reads whether the policy still reads back. It
//! does not detect an overrun: a thread with this policy that spun for
//! 2.5 s without yielding still read it back, so whether the kernel
//! demoted the thread for a while is not visible here.

use std::marker::PhantomData;
use std::time::Duration;

use serde::Serialize;

use super::cpu;

/// The CPU time each period may use.
pub const COMPUTATION: Duration = Duration::from_millis(1);
/// Within how long of its start each period's work must be done.
pub const CONSTRAINT: Duration = Duration::from_millis(2);

/// A time-constraint policy, in Mach absolute time units.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Policy {
    pub period: u32,
    pub computation: u32,
    pub constraint: u32,
    pub preemptible: bool,
}

/// `mach_timebase_info_data_t` (`<mach/mach_time.h>`; libc's copy is
/// deprecated in favour of a crate the workspace does not have).
#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
}

/// `duration` in Mach absolute time units (0 if the timebase is unreadable).
pub fn ticks(duration: Duration) -> u64 {
    let mut base = Timebase { numer: 0, denom: 0 };
    // SAFETY: writes the two fields of the live local passed.
    let status = unsafe { mach_timebase_info(&raw mut base) };
    if status != 0 || base.numer == 0 {
        return 0;
    }
    (duration.as_nanos() * u128::from(base.denom) / u128::from(base.numer)) as u64
}

fn this_thread() -> libc::thread_t {
    // SAFETY: names the calling thread, which is alive, without creating a
    // port right that would need releasing.
    unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) }
}

/// The calling thread's time-constraint policy, or `None` when it has none
/// (the kernel then says the values it returns are the defaults).
pub fn current() -> Result<Option<Policy>, String> {
    let mut raw = libc::thread_time_constraint_policy {
        period: 0,
        computation: 0,
        constraint: 0,
        preemptible: 0,
    };
    let mut count = libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT;
    let mut get_default: libc::boolean_t = 0;
    // SAFETY: `raw` is a `thread_time_constraint_policy` and `count` is its
    // length in `integer_t`; both out-pointers are live locals.
    let status = unsafe {
        libc::thread_policy_get(
            this_thread(),
            libc::THREAD_TIME_CONSTRAINT_POLICY as u32,
            (&raw mut raw).cast::<libc::integer_t>(),
            &raw mut count,
            &raw mut get_default,
        )
    };
    if status != 0 {
        return Err(format!("thread_policy_get failed: {status}"));
    }
    Ok((get_default == 0).then_some(Policy {
        period: raw.period,
        computation: raw.computation,
        constraint: raw.constraint,
        preemptible: raw.preemptible != 0,
    }))
}

fn set(policy: Option<Policy>) -> Result<(), String> {
    let thread = this_thread();
    let status = match policy {
        Some(p) => {
            let mut raw = libc::thread_time_constraint_policy {
                period: p.period,
                computation: p.computation,
                constraint: p.constraint,
                preemptible: libc::boolean_t::from(p.preemptible),
            };
            // SAFETY: `raw` is a `thread_time_constraint_policy`, passed
            // with its length in `integer_t`; the kernel only reads it.
            unsafe {
                libc::thread_policy_set(
                    thread,
                    libc::THREAD_TIME_CONSTRAINT_POLICY as u32,
                    (&raw mut raw).cast::<libc::integer_t>(),
                    libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
                )
            }
        }
        None => {
            let mut none: libc::integer_t = 0;
            // SAFETY: the standard (timeshare) policy carries no data: a
            // count of 0, so the kernel reads nothing behind the pointer.
            unsafe {
                libc::thread_policy_set(
                    thread,
                    libc::THREAD_STANDARD_POLICY as u32,
                    &raw mut none,
                    0,
                )
            }
        }
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("thread_policy_set failed: {status}"))
    }
}

/// What a thread's scheduling was before the arm: its policy and its class.
#[derive(Clone, Copy, Debug)]
struct Before {
    policy: Option<Policy>,
    /// The kernel's tier and relative priority.
    qos: Option<(i32, i32)>,
    /// pthread's class and relative priority, to ask for it back by.
    class: (libc::qos_class_t, i32),
}

impl Before {
    fn read() -> Result<Self, String> {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut relative: libc::c_int = 0;
        // SAFETY: both out-pointers are live locals of the declared types;
        // `pthread_self()` names the calling thread.
        let status = unsafe {
            libc::pthread_get_qos_class_np(libc::pthread_self(), &raw mut class, &raw mut relative)
        };
        if status != 0 {
            return Err(format!("pthread_get_qos_class_np failed: {status}"));
        }
        Ok(Self {
            policy: current()?,
            qos: cpu::kernel_qos(),
            class: (class, relative),
        })
    }
}

/// What [`Applied::restore`] put back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    /// The policy reads back as before [`apply`].
    pub policy: bool,
    /// The kernel's class tier reads back as before: false on this macOS
    /// whenever the thread had a class (see the module doc).
    pub class: bool,
}

/// The policy set on the calling thread, and what it replaced. Restored
/// when dropped if [`Self::restore`] was not called; it stays on the thread
/// that made it.
pub struct Applied {
    before: Before,
    /// What was asked for.
    pub policy: Policy,
    restored: Option<Restored>,
    _thread: PhantomData<*const ()>,
}

/// Set the time-constraint policy for `period` on the calling thread.
pub fn apply(period: Duration) -> Result<Applied, String> {
    let before = Before::read()?;
    let tick = |d: Duration| u32::try_from(ticks(d)).unwrap_or(u32::MAX);
    let policy = Policy {
        period: tick(period),
        computation: tick(COMPUTATION),
        constraint: tick(CONSTRAINT),
        preemptible: true,
    };
    if policy.computation == 0 {
        return Err("mach_timebase_info failed".to_owned());
    }
    set(Some(policy))?;
    Ok(Applied {
        before,
        policy,
        restored: None,
        _thread: PhantomData,
    })
}

impl Applied {
    /// Whether the thread's policy still reads back as the one set (not
    /// whether an overrun demoted it; see the module doc).
    pub fn reads_back(&self) -> bool {
        current().is_ok_and(|p| p == Some(self.policy))
    }

    /// Put the thread's earlier policy back, ask for its earlier class,
    /// and read both. A refused class (`EPERM`, the kernel's rule for a
    /// thread that took a legacy policy) shows as [`Restored::class`]
    /// false, not as an error; called again, it returns the first reading.
    pub fn restore(&mut self) -> Result<Restored, String> {
        if let Some(done) = self.restored {
            return Ok(done);
        }
        self.restored = Some(Restored::default());
        set(self.before.policy)?;
        let policy = current()? == self.before.policy;
        let (class, relative) = self.before.class;
        let had_class = self.before.qos.is_some_and(|(tier, _)| tier != 0);
        if had_class && !matches!(class, libc::qos_class_t::QOS_CLASS_UNSPECIFIED) {
            // SAFETY: changes only the calling thread's class; no pointers.
            let status = unsafe { libc::pthread_set_qos_class_self_np(class, relative) };
            if status != 0 && status != libc::EPERM {
                return Err(format!("pthread_set_qos_class_self_np failed: {status}"));
            }
        }
        let done = Restored {
            policy,
            class: cpu::kernel_qos() == self.before.qos,
        };
        self.restored = Some(done);
        Ok(done)
    }
}

impl Drop for Applied {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wake::cpu::Qos;

    /// The policy takes and drops the class, as the kernel does; the
    /// policy comes back and the class does not, on a user-interactive
    /// thread and on one left at the class it was born with.
    #[test]
    fn the_policy_is_set_and_restored_and_the_class_is_lost() {
        for class in [Some(Qos::UserInteractive), None] {
            std::thread::spawn(move || {
                if let Some(class) = class {
                    class.set_self().expect("class");
                }
                let before = Before::read().expect("read");
                assert_eq!(before.policy, None, "a fresh thread is timeshare");
                assert!(before.qos.is_some_and(|(tier, _)| tier != 0), "{before:?}");
                let period = Duration::from_nanos(8_333_333);
                let mut applied = apply(period).expect("time-constraint");
                let now = current().expect("read").expect("a time-constraint policy");
                assert_eq!(now, applied.policy);
                assert_eq!(u64::from(now.period), ticks(period));
                assert!(now.computation < now.constraint && now.constraint < now.period);
                assert!(applied.reads_back());
                assert_eq!(
                    cpu::kernel_qos_name(),
                    "unspecified",
                    "the kernel drops the class"
                );
                let restored = applied.restore().expect("restore");
                assert_eq!(
                    restored,
                    Restored {
                        policy: true,
                        class: false
                    },
                    "if the class came back, this macOS lifted the rule: update the module doc"
                );
                assert_eq!(
                    applied.restore(),
                    Ok(restored),
                    "a second call reads the first"
                );
                assert_eq!(current(), Ok(None), "timeshare again");
                assert!(!applied.reads_back());
                assert_eq!(cpu::kernel_qos_name(), "unspecified");
                assert_eq!(Qos::UserInteractive.set_self(), Err(libc::EPERM));
            })
            .join()
            .expect("policy thread");
        }
        // Dropped without `restore`: the policy is put back all the same.
        std::thread::spawn(|| {
            Qos::UserInteractive.set_self().expect("class");
            drop(apply(Duration::from_millis(8)).expect("time-constraint"));
            assert_eq!(current(), Ok(None));
        })
        .join()
        .expect("drop thread");
    }
}

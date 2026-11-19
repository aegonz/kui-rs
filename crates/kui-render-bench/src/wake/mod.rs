//! The wake-cost study's arms (R1w), on the harness's paced run.
//!
//! Counsel 3 read every timed region of a paced frame as 7-10x slower when
//! the thread slept between frames than when it spun, and named the likely
//! cause as the processor's state after sleep (an efficiency core at a low
//! clock, from the bench's default class and tiny duty), not the poll. Each
//! arm is a flag of `kui-render-bench run`; they compose, one arm per quiet
//! command:
//!
//! - E1 `--thread-class user-interactive`, against `inherit` (no call: the
//!   process's own class, as the acceptance run has);
//! - E2 `--counters`: each frame's thread instructions and cycles, the core
//!   it starts on, and the core layout ([`cpu`]);
//! - E3 `--time-constraint` ([`time_constraint`]);
//! - E4 `--spin-before-us N`: spin the last N µs before each slot, to learn
//!   the clock's ramp time; NOT FOR PRODUCT USE
//!   ([`crate::measure::pace::Pacer::spin_before`]);
//! - E5: start lateness (now minus the slot), in every arm;
//! - E6 `--work-interval` ([`work_interval`]; it implies E3);
//! - E7 `--side-work CLASS` ([`side`]).
//!
//! The run thread's policy is put back after each run and the report says
//! whether it read back as before. Its class does not come back after E3
//! or E6: the kernel refuses a class on a thread that took the
//! time-constraint policy ([`time_constraint`]); the report gives the
//! class before, during and after.

use std::time::Duration;

use serde::Serialize;

// `thread_selfcounts`, `pthread_cpu_number_np`, the QoS calls and `sysctl`,
// each with its safety argument.
#[allow(unsafe_code)]
pub mod cpu;
pub mod side;
// E3: `thread_policy_set` and its restore, each block with its argument.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod time_constraint;
// E6: AudioToolbox's work interval, each block with its argument.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod work_interval;

use cpu::Qos;

/// The time-constraint and work-interval period when a run is not paced.
const UNPACED_PERIOD: Duration = Duration::from_nanos(8_333_333);

/// A run's arms. The default is none: the run as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeSpec {
    /// E2: per-frame counters and core numbers.
    pub counters: bool,
    /// E3: the time-constraint policy for the run.
    pub time_constraint: bool,
    /// E4: spin this long before each paced slot (zero: sleep through).
    pub spin_before: Duration,
    /// E6: an audio work interval per frame, under E3's policy.
    pub work_interval: bool,
    /// E7: a busy thread beside the run thread, at this class.
    pub side_work: Option<Qos>,
}

impl WakeSpec {
    /// The arm's name in reports, starting with the run thread's class.
    pub fn label(&self, class: &str) -> String {
        let mut parts = vec![class.to_owned()];
        if self.time_constraint || self.work_interval {
            parts.push("time-constraint".to_owned());
        }
        if self.work_interval {
            parts.push("work-interval".to_owned());
        }
        if !self.spin_before.is_zero() {
            parts.push(format!("spin-{}us", self.spin_before.as_micros()));
        }
        if let Some(class) = self.side_work {
            parts.push(format!("side-{}", class.as_str()));
        }
        if self.counters {
            parts.push("counters".to_owned());
        }
        parts.join("+")
    }

    /// E4 learns a ramp time; its frames are not the product's.
    pub const fn not_for_product(&self) -> bool {
        !self.spin_before.is_zero()
    }
}

/// What an arm set, saw and put back over one run.
#[derive(Clone, Debug, Default, Serialize)]
pub struct WakeResult {
    /// The kernel's class for the run thread once the arm was set up (the
    /// time-constraint policy drops it to `unspecified`).
    pub class_during: &'static str,
    /// The kernel's class for the run thread once the arm was taken down.
    pub class_after: &'static str,
    /// E3: the policy asked for, whether it still held after the last
    /// frame (an overrun demotes it), and what read back as before once
    /// restored.
    pub time_constraint: Option<TimeConstraintRows>,
    /// E6: interval starts and finishes that returned an error.
    pub interval_errors: Option<u64>,
    /// E7: the busy thread's class and cores.
    pub side: Option<SideRows>,
    /// What could not be set up or put back.
    pub errors: Vec<String>,
}

/// E7's readings.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SideRows {
    pub class: &'static str,
    pub class_seen: &'static str,
    /// Readings per core number.
    pub cores: Vec<u64>,
}

/// E3's readings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TimeConstraintRows {
    /// Period, computation and constraint, in Mach absolute units.
    pub period: u32,
    pub computation: u32,
    pub constraint: u32,
    pub held_at_end: bool,
    /// The policy read back as before the run.
    pub policy_restored: bool,
    /// The kernel's class read back as before: false whenever the thread
    /// had one (the kernel's rule, not an arm failure).
    pub class_restored: bool,
}

/// An arm set up on the run thread; [`Self::finish`] takes it down there.
pub struct Arm {
    #[cfg(target_os = "macos")]
    policy: Option<time_constraint::Applied>,
    #[cfg(target_os = "macos")]
    interval: Option<work_interval::WorkInterval>,
    side: Option<side::SideWork>,
    result: WakeResult,
}

impl Arm {
    /// Set `spec` up on the calling thread for a run at `period`: the busy
    /// thread first, then the policy, then the work interval. What fails is
    /// recorded in [`WakeResult::errors`] and left unset.
    pub fn start(spec: &WakeSpec, period: Option<Duration>, cores: usize) -> Self {
        let period = period.unwrap_or(UNPACED_PERIOD);
        let mut result = WakeResult::default();
        let side = spec.side_work.and_then(|class| {
            side::SideWork::start(class, cores)
                .map_err(|e| result.errors.push(e))
                .ok()
        });
        #[cfg(target_os = "macos")]
        let mut arm = {
            let policy = (spec.time_constraint || spec.work_interval)
                .then(|| time_constraint::apply(period))
                .and_then(|r| r.map_err(|e| result.errors.push(e)).ok());
            let interval = (spec.work_interval && policy.is_some())
                .then(|| work_interval::WorkInterval::join(time_constraint::CONSTRAINT))
                .and_then(|r| r.map_err(|e| result.errors.push(e)).ok());
            Self {
                policy,
                interval,
                side,
                result,
            }
        };
        #[cfg(not(target_os = "macos"))]
        let mut arm = {
            let _ = period;
            if spec.time_constraint || spec.work_interval {
                result
                    .errors
                    .push("the time-constraint and work-interval arms need macOS".to_owned());
            }
            Self { side, result }
        };
        arm.result.class_during = cpu::kernel_qos_name();
        arm
    }

    /// A frame's work starts (E6: its interval opens).
    #[inline]
    pub fn frame_start(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(interval) = &mut self.interval {
            interval.start();
        }
    }

    /// A frame's work is done (E6: its interval closes).
    #[inline]
    pub fn frame_end(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(interval) = &mut self.interval {
            interval.finish();
        }
    }

    /// Take the arm down on the thread that set it up: leave the work
    /// interval, put the policy and class back, stop the busy thread.
    pub fn finish(self) -> WakeResult {
        let mut result = self.result;
        #[cfg(target_os = "macos")]
        {
            if let Some(interval) = self.interval {
                result.interval_errors = Some(interval.errors);
                drop(interval);
            }
            if let Some(mut policy) = self.policy {
                let held_at_end = policy.held();
                let restored = policy.restore().unwrap_or_else(|e| {
                    result.errors.push(e);
                    time_constraint::Restored::default()
                });
                if !restored.policy {
                    result
                        .errors
                        .push("the run thread's policy did not read back as before".to_owned());
                }
                result.time_constraint = Some(TimeConstraintRows {
                    period: policy.policy.period,
                    computation: policy.policy.computation,
                    constraint: policy.policy.constraint,
                    held_at_end,
                    policy_restored: restored.policy,
                    class_restored: restored.class,
                });
            }
        }
        if let Some(side) = self.side {
            let seen = side.finish();
            result.side = Some(SideRows {
                class: seen.class,
                class_seen: seen.class_seen,
                cores: seen.cores,
            });
        }
        result.class_after = cpu::kernel_qos_name();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arms_are_named_by_what_they_set() {
        let none = WakeSpec::default();
        assert_eq!(none.label("inherit"), "inherit");
        assert!(!none.not_for_product());
        let all = WakeSpec {
            counters: true,
            time_constraint: false,
            spin_before: Duration::from_micros(200),
            work_interval: true,
            side_work: Some(Qos::Utility),
        };
        assert_eq!(
            all.label("user-interactive"),
            "user-interactive+time-constraint+work-interval+spin-200us+side-utility+counters"
        );
        assert!(all.not_for_product());
    }

    /// The arm sets the policy, opens and closes intervals without
    /// errors, and puts the policy back (the class stays lost, the
    /// kernel's rule); the busy thread reports.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_arm_is_set_up_and_taken_down_on_its_thread() {
        std::thread::spawn(|| {
            Qos::UserInteractive.set_self().expect("class");
            // Utility, not background: a loaded machine can starve a
            // background thread for the whole of a short run.
            let spec = WakeSpec {
                work_interval: true,
                side_work: Some(Qos::Utility),
                ..WakeSpec::default()
            };
            let mut arm = Arm::start(&spec, Some(Duration::from_nanos(8_333_333)), 16);
            assert_eq!(arm.result.class_during, "unspecified");
            for _ in 0..25 {
                arm.frame_start();
                std::thread::sleep(Duration::from_millis(2));
                arm.frame_end();
            }
            let result = arm.finish();
            assert!(result.errors.is_empty(), "{result:?}");
            let rows = result.time_constraint.expect("time-constraint rows");
            assert!(rows.policy_restored && rows.held_at_end, "{rows:?}");
            assert!(!rows.class_restored, "{rows:?}");
            assert_eq!(result.class_after, "unspecified");
            assert_eq!(result.interval_errors, Some(0));
            let side = result.side.expect("side rows");
            assert_eq!(side.class_seen, "utility");
            assert!(side.cores.iter().sum::<u64>() > 0, "{side:?}");
        })
        .join()
        .expect("arm thread");
    }
}

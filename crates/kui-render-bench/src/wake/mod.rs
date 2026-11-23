//! The wake study's arms, on the harness's paced run.
//!
//! A paced frame's timed regions measured 7-10x slower when the thread
//! slept between frames than when it spun; the likely cause named was the
//! processor's state after the sleep (a slow core at a low clock), not the
//! poll. Each arm is a flag of `kui-render-bench run`; they compose, one
//! arm per quiet command, and the arms are named here once:
//!
//! - E1 `--thread-class user-interactive`, against `default` or `utility`
//!   (`inherit` makes no call; a command-line process's main thread is
//!   already user-interactive);
//! - E2 `--counters`: each frame's thread instructions and cycles, the core
//!   it starts on, and the core layout ([`cpu`]). The two reads sit between
//!   the wake and the frame's start, so the first kernel entry after the
//!   wake is theirs, not the frame's: compare arms with `--counters` on
//!   all of them;
//! - E3 `--time-constraint` (`time_constraint`, macOS only);
//! - E4 `--spin-before-us N`: spin the last N µs before each slot, to learn
//!   the clock's ramp time; the row reports the spin each wait did (none
//!   when the sleep woke after the slot); NOT FOR PRODUCT USE
//!   ([`crate::measure::pace::Pacer::spin_before`]);
//! - E5: start lateness (now minus the slot), in every arm;
//! - E6 `--work-interval` (`work_interval`, macOS only; it implies E3);
//! - E7 `--side-work CLASS` ([`side`]).
//!
//! The run thread's policy is put back after each run and the report says
//! whether it read back as before. Its class does not come back after E3
//! or E6: the kernel refuses a class on a thread that took the
//! time-constraint policy (`time_constraint`); the report gives the
//! class before, during and after. An arm that did not do what it names
//! (a refused class, a failed interval, a side thread at another class) is
//! an arm error.

use std::time::Duration;

use serde::Serialize;

// `thread_selfcounts`, `pthread_cpu_number_np`, the QoS calls and `sysctl`,
// each with its safety argument.
#[allow(unsafe_code)]
pub mod cpu;
pub mod side;
// `thread_policy_set` and its restore, each block with its argument.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod time_constraint;
// AudioToolbox's work interval, each block with its argument.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod work_interval;

use cpu::Qos;

/// The time-constraint and work-interval period when a run is not paced.
const UNPACED_PERIOD: Duration = Duration::from_nanos(8_333_333);

/// A run's arms. The default is none: the run as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeSpec {
    /// Per-frame counters and core numbers.
    pub counters: bool,
    /// The time-constraint policy for the run.
    pub time_constraint: bool,
    /// Spin this long before each paced slot (zero: sleep through).
    pub spin_before: Duration,
    /// An audio work interval per frame, under the time-constraint policy,
    /// with this deadline after the frame's slot.
    pub work_interval: Option<Duration>,
    /// A busy thread beside the run thread, at this class.
    pub side_work: Option<Qos>,
}

impl WakeSpec {
    /// The arm's name in reports, starting with the run thread's class.
    pub fn label(&self, class: &str) -> String {
        let mut parts = vec![class.to_owned()];
        if self.time_constraint || self.work_interval.is_some() {
            parts.push("time-constraint".to_owned());
        }
        if let Some(deadline) = self.work_interval {
            parts.push(format!("work-interval-{}us", deadline.as_micros()));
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

    /// A spin before the slot learns a ramp time; its frames are not the
    /// product's.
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
    /// The time-constraint policy asked for and what read back.
    pub time_constraint: Option<TimeConstraintRows>,
    /// Work-interval starts and finishes that returned an error.
    pub interval_errors: Option<u64>,
    /// The busy thread's class and cores.
    pub side: Option<SideRows>,
    /// What could not be set up or put back.
    pub errors: Vec<String>,
}

/// The side work's readings.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SideRows {
    pub class: &'static str,
    pub class_seen: &'static str,
    /// Readings per core number.
    pub cores: Vec<u64>,
}

/// The time-constraint policy's readings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TimeConstraintRows {
    /// Period, computation and constraint, in Mach absolute units.
    pub period: u32,
    pub computation: u32,
    pub constraint: u32,
    /// The policy still read back after the last frame. This does not
    /// detect an overrun: a thread that spun far past its computation
    /// still reads the policy back.
    pub policy_reads_back_at_end: bool,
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
            let policy = (spec.time_constraint || spec.work_interval.is_some())
                .then(|| time_constraint::apply(period))
                .and_then(|r| r.map_err(|e| result.errors.push(e)).ok());
            let interval = spec
                .work_interval
                .filter(|_| policy.is_some())
                .map(work_interval::WorkInterval::join)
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
            if spec.time_constraint || spec.work_interval.is_some() {
                result
                    .errors
                    .push("the time-constraint and work-interval arms need macOS".to_owned());
            }
            Self { side, result }
        };
        arm.result.class_during = cpu::kernel_qos_name();
        arm
    }

    /// A frame's wait returned `late` after its slot (the work interval
    /// opens, starting at the slot).
    #[inline]
    pub fn frame_start(&mut self, late: Duration) {
        #[cfg(target_os = "macos")]
        if let Some(interval) = &mut self.interval {
            interval.start(late);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = late;
    }

    /// A frame's work is done (the work interval closes).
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
                let policy_reads_back_at_end = policy.reads_back();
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
                    policy_reads_back_at_end,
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
        check(&mut result);
        result
    }
}

/// Raise what made the arm not the arm it names: work-interval calls that
/// failed (the run was then a time-constraint run), and a side thread that
/// did not run at its class.
fn check(result: &mut WakeResult) {
    if let Some(failed) = result.interval_errors.filter(|n| *n > 0) {
        result
            .errors
            .push(format!("{failed} work-interval starts or finishes failed"));
    }
    if let Some(side) = result.side.as_ref().filter(|s| s.class_seen != s.class) {
        result.errors.push(format!(
            "the side thread asked for {} and ran at {}",
            side.class, side.class_seen
        ));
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
            work_interval: Some(Duration::from_millis(2)),
            side_work: Some(Qos::Utility),
        };
        assert_eq!(
            all.label("user-interactive"),
            "user-interactive+time-constraint+work-interval-2000us+spin-200us+side-utility+counters"
        );
        assert!(all.not_for_product());
    }

    #[test]
    fn an_arm_that_did_not_do_what_it_names_is_an_error() {
        let mut fine = WakeResult {
            interval_errors: Some(0),
            side: Some(SideRows {
                class: "utility",
                class_seen: "utility",
                cores: vec![1],
            }),
            ..WakeResult::default()
        };
        check(&mut fine);
        assert!(fine.errors.is_empty(), "{fine:?}");
        let mut failed = WakeResult {
            interval_errors: Some(3),
            side: Some(SideRows {
                class: "utility",
                class_seen: "not set",
                cores: vec![1],
            }),
            ..WakeResult::default()
        };
        check(&mut failed);
        assert_eq!(
            failed.errors,
            [
                "3 work-interval starts or finishes failed",
                "the side thread asked for utility and ran at not set"
            ]
        );
    }

    /// The arm sets the policy, opens and closes intervals without
    /// errors, and puts the policy back (the class stays lost, the
    /// kernel's rule); the busy thread reports.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_arm_is_set_up_and_taken_down_on_its_thread() {
        std::thread::spawn(|| {
            Qos::UserInteractive.set_self().expect("class");
            let spec = WakeSpec {
                work_interval: Some(time_constraint::CONSTRAINT),
                side_work: Some(Qos::Background),
                ..WakeSpec::default()
            };
            let mut arm = Arm::start(&spec, Some(Duration::from_nanos(8_333_333)), 16);
            assert_eq!(arm.result.class_during, "unspecified");
            for _ in 0..25 {
                arm.frame_start(Duration::from_micros(20));
                std::thread::sleep(Duration::from_millis(2));
                arm.frame_end();
            }
            let result = arm.finish();
            assert!(result.errors.is_empty(), "{result:?}");
            let rows = result.time_constraint.expect("time-constraint rows");
            assert!(
                rows.policy_restored && rows.policy_reads_back_at_end,
                "{rows:?}"
            );
            assert!(!rows.class_restored, "{rows:?}");
            assert_eq!(result.class_after, "unspecified");
            assert_eq!(result.interval_errors, Some(0));
            let side = result.side.expect("side rows");
            assert_eq!(side.class_seen, "background");
            assert!(side.cores.iter().sum::<u64>() > 0, "{side:?}");
        })
        .join()
        .expect("arm thread");
    }
}

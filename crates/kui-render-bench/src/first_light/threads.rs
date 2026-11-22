//! First light's per-thread CPU table: the process's CPU in a run, split
//! by thread, as a share of one core.
//!
//! Two censuses of the process's threads, each thread's user and system
//! time with its name and its system-wide id: one on the frame thread right
//! after the first frame's present call (so the census costs the first
//! frame nothing), one on the main thread when it ends the run. The table
//! is their difference over the wall time between them, in groups:
//!
//! - `frame`: the thread that took the first census (kui-host's frame
//!   thread, which builds, encodes and presents every frame and waits for
//!   each start and present call);
//! - `link`: the display link's threads ([`is_link_thread`]: kui-frame's
//!   link thread, the view link's run loop that delivers its ticks, and
//!   the CoreVideo link's control thread);
//! - `main`: the thread that took the last census (winit's main thread:
//!   AppKit's events and the window's reads);
//! - `metal`: threads whose name holds `metal` (any case);
//! - `dispatch`: every other thread with no name: Grand Central Dispatch's
//!   workers, where Metal's command-buffer handlers and Core Animation's
//!   presented handlers run (a census sees a worker's time, not the queues
//!   it ran: a profiler's sample names those);
//! - `named`: every other named thread, each one listed;
//! - `exited`: the process's CPU that no thread in the last census holds
//!   (threads that ended between the two, such as workers the pool
//!   retired).
//!
//! Costs: a census is one `task_threads` call, two `thread_info` calls and
//! one port release per thread, and a vector and a name for each: about a
//! hundred system calls, twice per run, on no frame's path.

use serde::Serialize;

/// Whether a thread is one of the display link's.
///
/// They are `kui-link` (kui-frame's link thread: starts, stops and
/// deadlines), `kui-link-rl` (the run loop a view display link ticks on)
/// and `kui-cv-ctl` (a CoreVideo link's control thread).
pub fn is_link_thread(name: &str) -> bool {
    name.starts_with("kui-link") || name == "kui-cv-ctl"
}

/// One thread's CPU time at a census.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadTimes {
    /// The thread's system-wide id (`thread_identifier_info.thread_id`).
    pub id: u64,
    /// Its name (`pthread_setname_np`), empty when it has none.
    pub name: String,
    /// Its user and system time.
    pub cpu_ns: u64,
}

/// The process's threads at one instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Census {
    /// When it was taken (a `stamp_ns`).
    pub at_ns: u64,
    /// The id of the thread that took it.
    pub taker: u64,
    /// The process's CPU time (every thread, ended ones too).
    pub process_ns: u64,
    pub threads: Vec<ThreadTimes>,
}

/// A thread's group in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Frame,
    Link,
    Main,
    Metal,
    Dispatch,
    Named,
}

/// One thread's row.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ThreadRow {
    pub id: u64,
    pub name: String,
    pub group: Group,
    pub cpu_ns: u64,
    pub pct_of_a_core: f64,
}

/// The groups' shares of a core, and the process's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct GroupShares {
    pub frame: f64,
    pub link: f64,
    pub main: f64,
    pub metal: f64,
    pub dispatch: f64,
    pub named: f64,
    pub exited: f64,
    pub process: f64,
}

/// The table: the wall time it covers, the groups and every thread that
/// ran, busiest first.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CpuTable {
    pub wall_ns: u64,
    pub pct_of_a_core: GroupShares,
    pub threads: Vec<ThreadRow>,
}

impl CpuTable {
    /// The table from `first` to `last`, `None` when `last` is not later.
    /// The frame thread took `first` and the main thread `last`. A thread
    /// that is new in `last` counts from zero.
    pub fn of(first: &Census, last: &Census) -> Option<Self> {
        let wall_ns = last.at_ns.checked_sub(first.at_ns).filter(|ns| *ns > 0)?;
        let pct = |ns: u64| 100.0 * ns as f64 / wall_ns as f64;
        let mut shares = GroupShares::default();
        let mut held = 0_u64;
        let mut threads = Vec::with_capacity(last.threads.len());
        for thread in &last.threads {
            let before = first
                .threads
                .iter()
                .find(|old| old.id == thread.id)
                .map_or(0, |old| old.cpu_ns);
            let cpu_ns = thread.cpu_ns.saturating_sub(before);
            held += cpu_ns;
            let group = if thread.id == first.taker {
                Group::Frame
            } else if thread.id == last.taker {
                Group::Main
            } else if is_link_thread(&thread.name) {
                Group::Link
            } else if thread.name.to_ascii_lowercase().contains("metal") {
                Group::Metal
            } else if thread.name.is_empty() {
                Group::Dispatch
            } else {
                Group::Named
            };
            *match group {
                Group::Frame => &mut shares.frame,
                Group::Link => &mut shares.link,
                Group::Main => &mut shares.main,
                Group::Metal => &mut shares.metal,
                Group::Dispatch => &mut shares.dispatch,
                Group::Named => &mut shares.named,
            } += pct(cpu_ns);
            if cpu_ns > 0 {
                threads.push(ThreadRow {
                    id: thread.id,
                    name: thread.name.clone(),
                    group,
                    cpu_ns,
                    pct_of_a_core: pct(cpu_ns),
                });
            }
        }
        let process_ns = last.process_ns.saturating_sub(first.process_ns);
        shares.process = pct(process_ns);
        shares.exited = pct(process_ns.saturating_sub(held));
        threads.sort_by_key(|row| std::cmp::Reverse(row.cpu_ns));
        Some(Self {
            wall_ns,
            pct_of_a_core: shares,
            threads,
        })
    }

    /// The groups on one line.
    pub fn line(&self) -> String {
        let s = self.pct_of_a_core;
        format!(
            "frame {:.2}, link {:.2}, main {:.2}, metal {:.2}, dispatch {:.2}, named {:.2}, \
             exited {:.2}; process {:.2}",
            s.frame, s.link, s.main, s.metal, s.dispatch, s.named, s.exited, s.process
        )
    }
}

/// A census of the process's threads now, `None` where it cannot be read
/// (off macOS, or a call failed).
#[cfg(target_os = "macos")]
pub fn census(at_ns: u64) -> Option<Census> {
    mach::census(at_ns)
}

/// A census of the process's threads now, `None` where it cannot be read
/// (off macOS, or a call failed).
#[cfg(not(target_os = "macos"))]
pub fn census(_at_ns: u64) -> Option<Census> {
    None
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mach {
    use std::ffi::CStr;
    use std::mem::{MaybeUninit, size_of};
    use std::time::Duration;

    use libc::{
        KERN_SUCCESS, THREAD_EXTENDED_INFO, THREAD_EXTENDED_INFO_COUNT, THREAD_IDENTIFIER_INFO,
        THREAD_IDENTIFIER_INFO_COUNT, kern_return_t, mach_msg_type_number_t, mach_port_t,
        thread_act_array_t, thread_act_t, thread_extended_info_data_t, thread_flavor_t,
        thread_identifier_info_data_t, thread_info_t,
    };

    use super::{Census, ThreadTimes};

    // The libc crate has the first only as a deprecated wrapper and the
    // second not at all.
    unsafe extern "C" {
        // `<mach/mach_init.h>`: the task's own port, which the system's
        // `mach_task_self()` macro reads.
        static mach_task_self_: mach_port_t;
        // `<mach/mach_port.h>`.
        fn mach_port_deallocate(task: mach_port_t, name: mach_port_t) -> kern_return_t;
    }

    pub(super) fn census(at_ns: u64) -> Option<Census> {
        let process_ns = kui_host::app::ui_thread::process_cpu_time()
            .map(|cpu| u64::try_from(cpu.as_nanos()).unwrap_or(u64::MAX))?;
        let mut taker = 0_u64;
        // SAFETY: `pthread_self` is this thread's handle and `taker` a valid
        // u64 to write.
        if unsafe { libc::pthread_threadid_np(libc::pthread_self(), &raw mut taker) } != 0 {
            return None;
        }
        // SAFETY: a plain read of a port the system sets at launch and
        // never changes.
        let task = unsafe { mach_task_self_ };
        let mut list: thread_act_array_t = std::ptr::null_mut();
        let mut count: mach_msg_type_number_t = 0;
        // SAFETY: both out-pointers are valid; on success the kernel maps
        // an array of `count` thread ports (each a send right this task
        // now holds), released below.
        if unsafe { libc::task_threads(task, &raw mut list, &raw mut count) } != KERN_SUCCESS {
            return None;
        }
        let len = count as usize;
        let mut threads = Vec::with_capacity(len);
        for index in 0..len {
            // SAFETY: `list` holds `count` ports (the call succeeded).
            let port = unsafe { *list.add(index) };
            if let Some(times) = times(port) {
                threads.push(times);
            }
            // SAFETY: the port is a send right task_threads gave this task;
            // it is released once and not used again.
            unsafe { mach_port_deallocate(task, port) };
        }
        // SAFETY: the array task_threads mapped into this task, of `count`
        // ports, released once.
        unsafe {
            libc::vm_deallocate(
                task,
                list as libc::vm_address_t,
                len * size_of::<thread_act_t>(),
            )
        };
        Some(Census {
            at_ns,
            taker,
            process_ns,
            threads,
        })
    }

    /// One thread's id, name and CPU time; `None` when it ended while read.
    fn times(port: thread_act_t) -> Option<ThreadTimes> {
        let mut extended = MaybeUninit::<thread_extended_info_data_t>::zeroed();
        let mut count = THREAD_EXTENDED_INFO_COUNT;
        // SAFETY: `extended` has room for `count` words of the flavor's
        // struct, and the kernel writes at most `count` of them.
        let read = unsafe {
            libc::thread_info(
                port,
                THREAD_EXTENDED_INFO as thread_flavor_t,
                extended.as_mut_ptr().cast::<libc::integer_t>() as thread_info_t,
                &raw mut count,
            )
        };
        if read != KERN_SUCCESS {
            return None;
        }
        // SAFETY: zeroed, then written by a successful call: every field is
        // an integer or a byte, any value valid.
        let extended = unsafe { extended.assume_init() };
        let mut identifier = MaybeUninit::<thread_identifier_info_data_t>::zeroed();
        let mut count = THREAD_IDENTIFIER_INFO_COUNT;
        // SAFETY: as above, for the identifier flavor.
        let read = unsafe {
            libc::thread_info(
                port,
                THREAD_IDENTIFIER_INFO as thread_flavor_t,
                identifier.as_mut_ptr().cast::<libc::integer_t>() as thread_info_t,
                &raw mut count,
            )
        };
        if read != KERN_SUCCESS {
            return None;
        }
        // SAFETY: as above.
        let identifier = unsafe { identifier.assume_init() };
        let name = extended.pth_name.map(|byte| byte as u8);
        let name = CStr::from_bytes_until_nul(&name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // The kernel's user and system times, in ns.
        let cpu = Duration::from_nanos(extended.pth_user_time)
            + Duration::from_nanos(extended.pth_system_time);
        Some(ThreadTimes {
            id: identifier.thread_id,
            name,
            cpu_ns: u64::try_from(cpu.as_nanos()).unwrap_or(u64::MAX),
        })
    }

    #[cfg(test)]
    mod tests {
        use std::time::{Duration, Instant};

        use super::super::{CpuTable, Group};
        use super::census;

        /// The CPU time the spinner spins for: 10 ms over what the census
        /// must see.
        const SPIN: Duration = Duration::from_millis(30);
        /// How long the spinner may take to get it before the test gives up
        /// on a machine too loaded for it (as the CPU-time test in
        /// `kui_host::app::ui_thread` does); a pass returns long before.
        const SPIN_CAP: Duration = Duration::from_secs(10);

        /// This thread's own CPU time (user and system),
        /// `CLOCK_THREAD_CPUTIME_ID`: the kernel's count the census reads.
        fn thread_cpu() -> Duration {
            kui_host::app::ui_thread::thread_cpu_time().expect("a thread CPU clock")
        }

        /// Spin until this thread has had `cpu` of CPU time, or `cap` of
        /// wall time has passed; returns the CPU time it had. A wall-time
        /// spin gets less CPU than its length on a loaded machine (F-271:
        /// 17.5 ms in a 30 ms spin under the full floor).
        fn spin_cpu(cpu: Duration, cap: Duration) -> Duration {
            let start = thread_cpu();
            let end = Instant::now() + cap;
            loop {
                let had = thread_cpu().saturating_sub(start);
                if had >= cpu || Instant::now() >= end {
                    return had;
                }
                for _ in 0..1_000 {
                    std::hint::spin_loop();
                }
            }
        }

        #[test]
        fn a_census_sees_a_named_thread_spin_and_its_taker() {
            let first = census(1).expect("a census");
            let (go, wait) = std::sync::mpsc::channel::<()>();
            let (done, finished) = std::sync::mpsc::channel::<Duration>();
            let spinner = std::thread::Builder::new()
                .name("census-spinner".to_owned())
                .spawn(move || {
                    let had = spin_cpu(SPIN, SPIN_CAP);
                    done.send(had).expect("the test waits");
                    let _ = wait.recv();
                })
                .expect("a thread");
            let had = finished.recv().expect("the spinner spun");
            assert!(
                had >= SPIN,
                "the spinner had only {had:?} of CPU in {SPIN_CAP:?} of wall time: the machine is too loaded for this test"
            );
            let last = census(1 + 40_000_000).expect("a census");
            go.send(()).expect("the spinner waits");
            spinner.join().expect("the spinner");
            assert_eq!(first.taker, last.taker);
            assert!(first.threads.iter().any(|thread| thread.id == first.taker));
            let table = CpuTable::of(&first, &last).expect("a table");
            let row = table
                .threads
                .iter()
                .find(|row| row.name == "census-spinner")
                .expect("the spinner's row");
            assert_eq!(row.group, Group::Named);
            assert!(row.cpu_ns >= 20_000_000, "{row:?}");
            assert!(
                table.pct_of_a_core.process >= row.pct_of_a_core,
                "{table:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Census, CpuTable, Group, ThreadTimes};

    fn thread(id: u64, name: &str, cpu_ns: u64) -> ThreadTimes {
        ThreadTimes {
            id,
            name: name.to_owned(),
            cpu_ns,
        }
    }

    #[test]
    fn the_table_splits_the_process_by_group_and_owns_the_rest_to_exited_threads() {
        let first = Census {
            at_ns: 1_000_000_000,
            taker: 7,
            process_ns: 500_000_000,
            threads: vec![
                thread(1, "", 400_000_000),
                thread(7, "kui-first-light-frame", 50_000_000),
                thread(8, "kui-link", 10_000_000),
                thread(9, "", 5_000_000),
                thread(10, "com.Metal.Thing", 0),
                thread(13, "kui-link-rl", 1_000_000),
                thread(12, "com.apple.NSEventThread", 0),
            ],
        };
        // One second later: thread 9 ended and 11 and 14 are new; 50 ms ran
        // on threads gone by the last census.
        let last = Census {
            at_ns: 2_000_000_000,
            taker: 1,
            process_ns: 800_000_000,
            threads: vec![
                thread(1, "", 430_000_000),
                thread(7, "kui-first-light-frame", 150_000_000),
                thread(8, "kui-link", 20_000_000),
                thread(10, "com.Metal.Thing", 40_000_000),
                thread(11, "", 60_000_000),
                thread(12, "com.apple.NSEventThread", 3_000_000),
                thread(13, "kui-link-rl", 6_000_000),
                thread(14, "kui-cv-ctl", 2_000_000),
            ],
        };
        let table = CpuTable::of(&first, &last).expect("a table");
        let s = table.pct_of_a_core;
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert_eq!(table.wall_ns, 1_000_000_000);
        assert!(close(s.frame, 10.0), "{s:?}");
        assert!(close(s.main, 3.0), "{s:?}");
        assert!(close(s.link, 1.7), "{s:?}");
        assert!(close(s.metal, 4.0), "{s:?}");
        assert!(close(s.dispatch, 6.0), "{s:?}");
        assert!(close(s.named, 0.3), "{s:?}");
        assert!(close(s.process, 30.0), "{s:?}");
        assert!(close(s.exited, 30.0 - 25.0), "{s:?}");
        let order: Vec<(u64, Group)> = table.threads.iter().map(|r| (r.id, r.group)).collect();
        assert_eq!(
            order,
            [
                (7, Group::Frame),
                (11, Group::Dispatch),
                (10, Group::Metal),
                (1, Group::Main),
                (8, Group::Link),
                (13, Group::Link),
                (12, Group::Named),
                (14, Group::Link),
            ]
        );
        assert!(CpuTable::of(&last, &first).is_none());
    }
}

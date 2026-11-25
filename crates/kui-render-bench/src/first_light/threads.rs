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
//! Each census also reads every thread's base and current priority and the
//! process's Darwin role, so a run says which priority it had ([`Priority`],
//! F-375); [`Priorities`] pairs the frame thread's and each `kui-raster`
//! thread's `[base, current]` for the glyph read.
//! A process the agents launch has the default role and every thread at 31.
//! The orchestrator's `at-owner-priority.sh` gives a process the UI-focal
//! role: a census on a user-interactive thread (as kui-host's frame thread
//! is) then reads 47 in this module's test, the base the owner's frontmost
//! app gives its frame thread *(inferred: the role's priority, read in the
//! agents' tree)*. A wrapped window run has not been read yet, and its
//! other threads may sit higher than the owner's app's do, so a run's line
//! also counts its threads by base.
//!
//! Costs: a census is one `task_threads` call, two `thread_info` calls and
//! one port release per thread, one `getpriority` call, and a vector and a
//! name for each: about a hundred system calls, twice per run, on no
//! frame's path.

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
    /// Its base scheduling priority (`thread_extended_info.pth_priority`).
    pub base_priority: i32,
    /// Its current scheduling priority (`thread_extended_info.pth_curpri`).
    pub cur_priority: i32,
}

/// The frame thread's and the raster worker's priorities at one census.
///
/// A process launched under some hosts (certain launcher hosts) runs its threads at
/// base 31 whatever their QoS class asks for, where the owner's launch
/// gives 47; a run at 31 reads late wakes the owner never sees (F-337;
/// see [`Priority`] / `priority`, F-375).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Priorities {
    /// `[base, current]` of the thread with the frame thread's id.
    pub frame: Option<[i32; 2]>,
    /// `[base, current]` of each `kui-raster` thread (the glyph worker a
    /// frame may wait on).
    pub raster: Vec<[i32; 2]>,
}

impl Priorities {
    /// The priorities in `census` of the thread `frame` and of every
    /// `kui-raster` thread.
    pub fn of(census: &Census, frame: u64) -> Self {
        let pair = |thread: &ThreadTimes| [thread.base_priority, thread.cur_priority];
        Self {
            frame: census
                .threads
                .iter()
                .find(|thread| thread.id == frame)
                .map(pair),
            raster: census
                .threads
                .iter()
                .filter(|thread| thread.name == "kui-raster")
                .map(pair)
                .collect(),
        }
    }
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
    /// The process's Darwin role (`getpriority(PRIO_DARWIN_ROLE, 0)`),
    /// `None` when it could not be read.
    pub role: Option<i32>,
    pub threads: Vec<ThreadTimes>,
}

/// A Darwin role's name (`PRIO_DARWIN_ROLE_*` in `<sys/resource.h>`), or
/// `unknown <n>` for a role that header does not name.
pub fn role_name(role: i32) -> String {
    match role {
        0 => "default",
        1 => "ui_focal",
        2 => "ui",
        3 => "non_ui",
        4 => "ui_non_focal",
        5 => "tal_launch",
        6 => "darwin_bg",
        _ => return format!("unknown {role}"),
    }
    .to_owned()
}

/// How many of a census's threads have one base priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct BaseCount {
    pub base: i32,
    pub threads: usize,
}

/// The priority a run had (F-375).
///
/// The process's Darwin role and the frame and main threads' base
/// priorities, at the census after the first present call and at the run's
/// end, and the end census's threads counted by base. A loaded-latency
/// reading is the reading of its priority: at 31 the frame thread shares
/// the cores with every build thread, at 47 it goes first (F-337: a 6.5 ms
/// loaded p99 at 31, none at 47). The frame thread's base alone does not
/// make a run the owner's: the threads it waits on (the link, Metal,
/// dispatch, main) may sit higher or lower than in the owner's app, hence
/// the counts.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Priority {
    /// The role after the first present call.
    pub role: Option<String>,
    /// The role at the run's end.
    pub role_at_end: Option<String>,
    /// The frame thread's base priority after the first present call.
    pub frame_base: Option<i32>,
    /// The frame thread's at the run's end.
    pub frame_base_at_end: Option<i32>,
    /// The main thread's at the run's end.
    pub main_base_at_end: Option<i32>,
    /// The end census's threads by base priority, highest first; empty
    /// without that census.
    pub bases_at_end: Vec<BaseCount>,
}

impl Priority {
    /// The priority from the frame thread's census (`first`) and the main
    /// thread's at the run's end (`last`, `None` when it was not taken).
    pub fn of(first: &Census, last: Option<&Census>) -> Self {
        let base = |census: &Census, id: u64| {
            census
                .threads
                .iter()
                .find(|thread| thread.id == id)
                .map(|thread| thread.base_priority)
        };
        let mut bases_at_end: Vec<BaseCount> = Vec::new();
        for thread in last.map_or(&[][..], |last| &last.threads[..]) {
            match bases_at_end
                .iter_mut()
                .find(|count| count.base == thread.base_priority)
            {
                Some(count) => count.threads += 1,
                None => bases_at_end.push(BaseCount {
                    base: thread.base_priority,
                    threads: 1,
                }),
            }
        }
        bases_at_end.sort_unstable_by_key(|count| std::cmp::Reverse(count.base));
        Self {
            role: first.role.map(role_name),
            role_at_end: last.and_then(|last| last.role).map(role_name),
            frame_base: base(first, first.taker),
            frame_base_at_end: last.and_then(|last| base(last, first.taker)),
            main_base_at_end: last.and_then(|last| base(last, last.taker)),
            bases_at_end,
        }
    }

    /// The priority on one line, for the run's header and every verdict
    /// that quotes it.
    pub fn line(&self) -> String {
        let or_none = |value: Option<String>| value.unwrap_or_else(|| "none".to_owned());
        let number = |value: Option<i32>| or_none(value.map(|n| n.to_string()));
        let bases = if self.bases_at_end.is_empty() {
            "none".to_owned()
        } else {
            self.bases_at_end
                .iter()
                .map(|count| format!("{} x{}", count.base, count.threads))
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "role {} ({} at the end); frame thread base {} ({} at the end); main thread base {} \
             at the end; threads by base at the end: {bases} (see F-375)",
            or_none(self.role.clone()),
            or_none(self.role_at_end.clone()),
            number(self.frame_base),
            number(self.frame_base_at_end),
            number(self.main_base_at_end),
        )
    }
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
    /// Its base priority at the last census.
    pub base_priority: i32,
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
                    base_priority: thread.base_priority,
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

    /// `PRIO_DARWIN_ROLE` in `<sys/resource.h>`, which the libc crate
    /// lacks: `getpriority`'s `which` for the process's Darwin role.
    const PRIO_DARWIN_ROLE: libc::c_int = 6;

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
        // SAFETY: a plain system call on this process; a role is never
        // negative, so -1 is the error.
        let role = unsafe { libc::getpriority(PRIO_DARWIN_ROLE, 0) };
        Some(Census {
            at_ns,
            taker,
            process_ns,
            role: (role >= 0).then_some(role),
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
            base_priority: extended.pth_priority,
            cur_priority: extended.pth_curpri,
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
            // The role and every base priority are read (F-375): a role is
            // never negative, a base priority is 0 to 127.
            assert!(first.role.is_some_and(|role| role >= 0), "{:?}", first.role);
            assert!(
                last.threads
                    .iter()
                    .all(|thread| (0..=127).contains(&thread.base_priority)),
                "{:?}",
                last.threads
            );
            let priority = super::super::Priority::of(&first, Some(&last));
            assert!(
                priority.frame_base.is_some_and(|base| base > 0),
                "{priority:?}"
            );
            // Every thread of the last census is counted once, by its base.
            assert_eq!(
                priority
                    .bases_at_end
                    .iter()
                    .map(|count| count.threads)
                    .sum::<usize>(),
                last.threads.len(),
                "{priority:?}"
            );
            eprintln!("two censuses' priority: {}", priority.line());
            // The kernel's priorities: a user thread's are in 1..=127.
            let own = super::super::Priorities::of(&first, first.taker);
            let [base, current] = own.frame.expect("the taker's priorities");
            assert!(
                (1..=127).contains(&base) && (1..=127).contains(&current),
                "{own:?}"
            );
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

        /// A census taken on a thread at the user-interactive QoS class, as
        /// kui-host's frame thread is (`kui_frame::qos`), reads the role and
        /// that thread's base priority. Shown with --nocapture: in the
        /// agents' shell it reads `default` and 31; run under the
        /// orchestrator's at-owner-priority.sh, `ui_focal` and 47 (F-375).
        #[test]
        fn a_census_on_a_user_interactive_thread_reads_its_priority() {
            let priority = std::thread::spawn(|| {
                // SAFETY: changes only the calling thread's QoS class.
                let status = unsafe {
                    libc::pthread_set_qos_class_self_np(
                        libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                        0,
                    )
                };
                assert_eq!(status, 0);
                let first = census(1).expect("a census");
                super::super::Priority::of(&first, None)
            })
            .join()
            .expect("the census thread");
            eprintln!("census priority: {}", priority.line());
            assert!(priority.role.is_some(), "{priority:?}");
            assert!(
                priority.frame_base.is_some_and(|base| base > 0),
                "{priority:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BaseCount, Census, CpuTable, Group, Priorities, Priority, ThreadTimes};

    fn thread(id: u64, name: &str, cpu_ns: u64) -> ThreadTimes {
        ThreadTimes {
            id,
            name: name.to_owned(),
            cpu_ns,
            base_priority: 31,
            cur_priority: 31,
        }
    }

    #[test]
    fn the_priorities_are_the_frame_threads_and_each_raster_threads() {
        let mut threads = vec![
            thread(1, "", 0),
            thread(7, "kui-first-light-frame", 0),
            thread(9, "kui-raster", 0),
        ];
        threads[1].base_priority = 47;
        threads[1].cur_priority = 46;
        threads[2].cur_priority = 37;
        let census = Census {
            at_ns: 1,
            taker: 7,
            process_ns: 0,
            role: None,
            threads,
        };
        assert_eq!(
            Priorities::of(&census, 7),
            Priorities {
                frame: Some([47, 46]),
                raster: vec![[31, 37]],
            }
        );
        assert_eq!(Priorities::of(&census, 8).frame, None);
    }

    #[test]
    fn the_table_splits_the_process_by_group_and_owns_the_rest_to_exited_threads() {
        let first = Census {
            at_ns: 1_000_000_000,
            taker: 7,
            process_ns: 500_000_000,
            role: Some(0),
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
            role: Some(0),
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

    fn census(taker: u64, role: Option<i32>, threads: &[(u64, i32)]) -> Census {
        Census {
            at_ns: 1,
            taker,
            process_ns: 1,
            role,
            threads: threads
                .iter()
                .map(|&(id, base_priority)| ThreadTimes {
                    base_priority,
                    ..thread(id, "", 1)
                })
                .collect(),
        }
    }

    /// The frame thread is the first census's taker, the main thread the
    /// last's; each base is read from its own census, and the last
    /// census's threads are counted by base, highest first.
    #[test]
    fn the_priority_names_the_role_and_the_frame_and_main_threads_bases() {
        let first = census(7, Some(1), &[(1, 46), (7, 47), (9, 4)]);
        let last = census(
            1,
            Some(4),
            &[(1, 46), (7, 37), (9, 4), (11, 46), (12, 37), (13, 37)],
        );
        let priority = Priority::of(&first, Some(&last));
        let count = |base, threads| BaseCount { base, threads };
        assert_eq!(
            priority,
            Priority {
                role: Some("ui_focal".to_owned()),
                role_at_end: Some("ui_non_focal".to_owned()),
                frame_base: Some(47),
                frame_base_at_end: Some(37),
                main_base_at_end: Some(46),
                bases_at_end: vec![count(46, 2), count(37, 3), count(4, 1)],
            }
        );
        assert_eq!(
            priority.line(),
            "role ui_focal (ui_non_focal at the end); frame thread base 47 (37 at the end); \
             main thread base 46 at the end; threads by base at the end: 46 x2, 37 x3, 4 x1 \
             (see F-375)"
        );
    }

    /// What a census could not read is `none`, not a number.
    #[test]
    fn a_priority_not_read_says_none() {
        let first = census(7, None, &[(1, 31)]);
        let priority = Priority::of(&first, None);
        assert_eq!(priority.frame_base, None);
        assert!(priority.bases_at_end.is_empty());
        assert_eq!(
            priority.line(),
            "role none (none at the end); frame thread base none (none at the end); main thread \
             base none at the end; threads by base at the end: none (see F-375)"
        );
    }

    /// A role `<sys/resource.h>` does not name keeps its number.
    #[test]
    fn an_unknown_role_keeps_its_number() {
        assert_eq!(super::role_name(1), "ui_focal");
        assert_eq!(super::role_name(6), "darwin_bg");
        assert_eq!(super::role_name(9), "unknown 9");
        let priority = Priority::of(&census(7, Some(9), &[(7, 31)]), None);
        assert_eq!(priority.role.as_deref(), Some("unknown 9"));
    }
}

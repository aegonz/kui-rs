//! What the wake study reads of a thread: its instructions and cycles, the
//! core it runs on, its scheduling class, and the processor's core layout.
//!
//! - Instructions and cycles: the `thread_selfcounts` system call, kind 1
//!   (`<sys/syscall.h>`), the thread scope kui-ab's counters read. They are
//!   the calling thread's own hardware counters, kernel-mode work included.
//! - The core: `pthread_cpu_number_np`, read at a frame's start.
//! - The class: the kernel's QoS tier (`thread_policy_get`,
//!   `THREAD_QOS_POLICY`), not pthread's cached copy, so a policy change
//!   that drops the class (the time-constraint policy does) shows.
//! - The layout: `sysctl hw.nperflevels` and `hw.perflevel<N>.*`, level 0
//!   the fastest. The kernel numbers the cores from the slowest level up
//!   (here cores 0-3 are the efficiency cluster and 4-11 the two
//!   performance clusters); a test holds this to the device tree's
//!   `logical-cpu-id` and `cluster-type` for every core. Where a class's
//!   thread runs is no check of the numbering: a background thread that
//!   spins runs on the performance cores too.

use std::ffi::{CString, c_int, c_void};

use serde::Serialize;

/// `SYS_thread_selfcounts` (`<sys/syscall.h>`).
#[cfg(target_os = "macos")]
const SYS_THREAD_SELFCOUNTS: c_int = 186;
/// `thread_selfcounts` kind 1: `[instructions, cycles]`.
#[cfg(target_os = "macos")]
const THREAD_SELFCOUNTS_CPI: c_int = 1;
/// `THREAD_QOS_POLICY` (`<mach/thread_policy.h>`).
#[cfg(target_os = "macos")]
const THREAD_QOS_POLICY: u32 = 9;

/// A thread's instructions retired and cycles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ThreadCounts {
    pub instructions: u64,
    pub cycles: u64,
}

impl ThreadCounts {
    /// The calling thread's counts so far; `None` when they cannot be read.
    pub fn now() -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            let mut counts = [0_u64; 2];
            // SAFETY: kind 1 writes two `uint64_t` into the 16-byte buffer
            // passed with its size; nothing else is read or kept.
            let status = unsafe {
                libc::syscall(
                    SYS_THREAD_SELFCOUNTS,
                    THREAD_SELFCOUNTS_CPI,
                    counts.as_mut_ptr().cast::<c_void>(),
                    std::mem::size_of_val(&counts),
                )
            };
            (status == 0).then_some(Self {
                instructions: counts[0],
                cycles: counts[1],
            })
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// The counts from `earlier` to `self`.
    #[must_use]
    pub const fn since(self, earlier: Self) -> Self {
        Self {
            instructions: self.instructions.saturating_sub(earlier.instructions),
            cycles: self.cycles.saturating_sub(earlier.cycles),
        }
    }
}

/// The core the calling thread runs on now.
pub fn core() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let mut cpu: libc::size_t = 0;
        // SAFETY: writes one `size_t` into the live local passed.
        let status = unsafe { libc::pthread_cpu_number_np(&raw mut cpu) };
        (status == 0).then(|| u32::try_from(cpu).ok()).flatten()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// A QoS class the study asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qos {
    UserInteractive,
    UserInitiated,
    Default,
    Utility,
    Background,
}

impl Qos {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserInteractive => "user-interactive",
            Self::UserInitiated => "user-initiated",
            Self::Default => "default",
            Self::Utility => "utility",
            Self::Background => "background",
        }
    }

    /// Run the calling thread at this class: the same call
    /// `kui_frame::qos` makes (the bench cannot depend on kui-frame, which
    /// links AppKit). The error is the call's error number.
    pub fn set_self(self) -> Result<(), i32> {
        #[cfg(target_os = "macos")]
        {
            use libc::qos_class_t as Q;
            let class = match self {
                Self::UserInteractive => Q::QOS_CLASS_USER_INTERACTIVE,
                Self::UserInitiated => Q::QOS_CLASS_USER_INITIATED,
                Self::Default => Q::QOS_CLASS_DEFAULT,
                Self::Utility => Q::QOS_CLASS_UTILITY,
                Self::Background => Q::QOS_CLASS_BACKGROUND,
            };
            // SAFETY: changes only the calling thread's class; no pointers.
            let status = unsafe { libc::pthread_set_qos_class_self_np(class, 0) };
            if status == 0 { Ok(()) } else { Err(status) }
        }
        #[cfg(not(target_os = "macos"))]
        Err(-1)
    }
}

/// The kernel's QoS tier for the calling thread and its relative priority,
/// or `None` when unreadable.
///
/// Tier 0 is unspecified (no class, as under the time-constraint policy),
/// 4 the default class, 6 user-interactive.
pub fn kernel_qos() -> Option<(i32, i32)> {
    #[cfg(target_os = "macos")]
    {
        let mut info = [0_i32; 2];
        let mut count: libc::mach_msg_type_number_t = 2;
        let mut get_default: libc::boolean_t = 0;
        // SAFETY: `info` holds the two `integer_t` of a
        // `thread_qos_policy`, `count` says so, and both out-pointers are
        // live locals; the port names the calling thread without a new
        // right.
        let status = unsafe {
            libc::thread_policy_get(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                THREAD_QOS_POLICY,
                info.as_mut_ptr(),
                &raw mut count,
                &raw mut get_default,
            )
        };
        (status == 0).then_some(info.into())
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// [`kernel_qos`]'s tier by name.
pub fn kernel_qos_name() -> &'static str {
    match kernel_qos().map(|(tier, _)| tier) {
        None => "unreadable",
        Some(0) => "unspecified",
        Some(1) => "maintenance",
        Some(2) => "background",
        Some(3) => "utility",
        Some(4) => "default",
        Some(5) => "user-initiated",
        Some(6) => "user-interactive",
        Some(_) => "other",
    }
}

/// One performance level: its name and how its cores are numbered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Level {
    /// `Performance` or `Efficiency`.
    pub name: String,
    /// The level's first core number.
    pub first: u32,
    /// Its logical cores.
    pub cores: u32,
    /// Cores per cluster (per L2 cache).
    pub per_cluster: u32,
}

/// The processor's cores by level and cluster.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CoreLayout {
    /// Fastest first, as `hw.perflevel0` is.
    pub levels: Vec<Level>,
}

impl CoreLayout {
    /// The layout from `(name, logical cores, cores per cluster)` per
    /// level, fastest first; the cores are numbered from the last level up.
    /// Zero cores per cluster (unread) is one cluster for the level.
    pub fn from_levels(levels: &[(&str, u32, u32)]) -> Self {
        let mut first = 0;
        let mut out: Vec<Level> = levels
            .iter()
            .rev()
            .map(|&(name, cores, per_cluster)| {
                let level = Level {
                    name: name.to_owned(),
                    first,
                    cores,
                    per_cluster: if per_cluster == 0 {
                        cores
                    } else {
                        per_cluster.min(cores)
                    }
                    .max(1),
                };
                first += cores;
                level
            })
            .collect();
        out.reverse();
        Self { levels: out }
    }

    /// This machine's layout, from `sysctl`.
    pub fn read() -> Option<Self> {
        let n = sysctl_u32("hw.nperflevels")?;
        let mut levels = Vec::new();
        for i in 0..n {
            let name = sysctl_string(&format!("hw.perflevel{i}.name"))?;
            let cores = sysctl_u32(&format!("hw.perflevel{i}.logicalcpu"))?;
            let per = sysctl_u32(&format!("hw.perflevel{i}.cpusperl2")).unwrap_or(cores);
            levels.push((name, cores, per));
        }
        let named: Vec<(&str, u32, u32)> = levels
            .iter()
            .map(|(n, c, p)| (n.as_str(), *c, *p))
            .collect();
        Some(Self::from_levels(&named))
    }

    /// Every core number.
    pub fn cores(&self) -> u32 {
        self.levels.iter().map(|l| l.cores).sum()
    }

    /// The cluster `core` belongs to, named `<level><n>:<first>-<last>`,
    /// clusters numbered from 0 within a level.
    pub fn cluster(&self, core: u32) -> Option<String> {
        let level = self
            .levels
            .iter()
            .find(|l| (l.first..l.first + l.cores).contains(&core))?;
        let n = (core - level.first) / level.per_cluster;
        let first = level.first + n * level.per_cluster;
        let last = (first + level.per_cluster).min(level.first + level.cores) - 1;
        Some(format!("{}{n}:{first}-{last}", level.name))
    }

    /// The level `core` belongs to (`Performance`, `Efficiency`).
    pub fn level(&self, core: u32) -> Option<&str> {
        self.levels
            .iter()
            .find(|l| (l.first..l.first + l.cores).contains(&core))
            .map(|l| l.name.as_str())
    }
}

#[cfg(not(target_os = "macos"))]
const fn sysctl_raw(_: &str, _: &mut [u8]) -> Option<usize> {
    None
}

#[cfg(target_os = "macos")]
fn sysctl_raw(name: &str, buffer: &mut [u8]) -> Option<usize> {
    let name = CString::new(name).ok()?;
    let mut len = buffer.len();
    // SAFETY: `name` is NUL-terminated; `buffer` is writable for `len`
    // bytes and `len` is updated with the bytes written; no new value is
    // set (null, 0).
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast::<c_void>(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0).then_some(len)
}

fn sysctl_u32(name: &str) -> Option<u32> {
    let mut bytes = [0_u8; 4];
    (sysctl_raw(name, &mut bytes)? == 4).then(|| u32::from_ne_bytes(bytes))
}

fn sysctl_string(name: &str) -> Option<String> {
    let mut bytes = [0_u8; 64];
    let len = sysctl_raw(name, &mut bytes)?;
    let text = bytes.get(..len)?.split(|b| *b == 0).next()?;
    String::from_utf8(text.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cores_are_numbered_from_the_slowest_level_up() {
        // This machine's shape: 8 performance cores in clusters of 4 and 4
        // efficiency cores, slowest numbered first.
        let layout = CoreLayout::from_levels(&[("Performance", 8, 4), ("Efficiency", 4, 4)]);
        assert_eq!(layout.cores(), 12);
        assert_eq!(layout.cluster(0).as_deref(), Some("Efficiency0:0-3"));
        assert_eq!(layout.cluster(3).as_deref(), Some("Efficiency0:0-3"));
        assert_eq!(layout.cluster(4).as_deref(), Some("Performance0:4-7"));
        assert_eq!(layout.cluster(11).as_deref(), Some("Performance1:8-11"));
        assert_eq!(layout.level(9), Some("Performance"));
        assert_eq!(layout.cluster(12), None);
        // One level, one cluster.
        let one = CoreLayout::from_levels(&[("Performance", 6, 0)]);
        assert_eq!(one.cluster(5).as_deref(), Some("Performance0:0-5"));
    }

    /// The `sysctl` layout against the device tree for every logical core:
    /// its `cluster-type` names its level, and cores share a cluster in the
    /// layout exactly when they share a `logical-cluster-id`.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_layout_matches_the_device_tree() {
        let layout = CoreLayout::read().expect("sysctl hw.perflevel*");
        let out = std::process::Command::new("/usr/sbin/ioreg")
            .args(["-p", "IODeviceTree", "-n", "cpus", "-r", "-d", "2", "-l"])
            .output()
            .expect("ioreg");
        let text = String::from_utf8_lossy(&out.stdout);
        let value = |line: &str| line.rsplit(' ').next().and_then(|v| v.parse::<u32>().ok());
        let (mut id, mut kind, mut cluster) = (None, None::<char>, None);
        let mut seen = std::collections::BTreeMap::new();
        for line in text.lines() {
            if line.contains("\"logical-cpu-id\" = ") {
                id = value(line);
            } else if line.contains("\"logical-cluster-id\" = ") {
                cluster = value(line);
            } else if line.contains("\"cluster-type\" = <\"") {
                kind = line.split("<\"").nth(1).and_then(|v| v.chars().next());
            }
            if let (Some(core), Some(k), Some(c)) = (id, kind, cluster) {
                let level = layout.level(core).expect("core in the layout");
                assert_eq!(level.chars().next(), Some(k), "core {core}: {layout:?}");
                seen.insert(core, (c, layout.cluster(core).expect("a cluster")));
                (id, kind, cluster) = (None, None, None);
            }
        }
        assert_eq!(seen.len(), layout.cores() as usize, "{text}");
        for (a, (tree_a, named_a)) in &seen {
            for (b, (tree_b, named_b)) in &seen {
                assert_eq!(tree_a == tree_b, named_a == named_b, "cores {a} and {b}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn counters_and_class_read_on_the_calling_thread() {
        let before = ThreadCounts::now().expect("thread_selfcounts");
        std::hint::black_box((0..1_000_000_u64).map(|i| i ^ 7).sum::<u64>());
        let spent = ThreadCounts::now()
            .expect("thread_selfcounts")
            .since(before);
        assert!(
            spent.instructions >= 1_000_000 && spent.cycles > 0,
            "{spent:?}"
        );
        assert!(core().is_some_and(|c| c < 1024));
        std::thread::spawn(|| {
            Qos::Utility.set_self().expect("utility");
            assert_eq!(kernel_qos_name(), "utility");
            Qos::UserInteractive.set_self().expect("user-interactive");
            assert_eq!(kernel_qos_name(), "user-interactive");
        })
        .join()
        .expect("class thread");
    }
}

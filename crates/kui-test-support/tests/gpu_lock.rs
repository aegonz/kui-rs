//! The GPU section's lock across processes: this test binary runs copies
//! of itself as the other processes ([`worker`]).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use kui_test_support::gpu_lock::{
    self, GpuSection, Holder, LOCK_ENV, SECTIONS_ENV, WentOn, hold_at, overlaps, sections,
};

/// What a [`worker`] copy does: `sections`, `hold`, `pass` or `chain`.
const ROLE_ENV: &str = "KUI_TEST_SUPPORT_WORKER";
/// The file a `hold` worker writes once it holds the lock.
const READY_ENV: &str = "KUI_TEST_SUPPORT_READY";
/// Sections each `sections` worker runs.
const ROUNDS: usize = 20;
/// Processes that take turns.
const PROCESSES: usize = 3;
/// A section's work: a sleep, no GPU.
const WORK: Duration = Duration::from_millis(5);
/// Sections a `chain` worker runs back to back, each [`CHAIN_WORK`] long.
/// Its gaps are a few microseconds: a waiter that only tried every
/// 50 ms would land in one about once in a thousand tries.
const CHAIN: u32 = 50;
const CHAIN_WORK: Duration = Duration::from_millis(100);

/// A fresh directory for one test's files.
fn scratch(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kui-test-support-{test}-{}", std::process::id()));
    // A run before with the same pid may have left its files.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// A copy of this test binary running [`worker`] as `role`.
fn spawn(role: &str, lock: &Path, sections: Option<&Path>, ready: Option<&Path>) -> Child {
    worker_command(role, lock, sections, ready)
        .spawn()
        .expect("a worker process")
}

/// The command [`spawn`] runs.
fn worker_command(
    role: &str,
    lock: &Path,
    sections: Option<&Path>,
    ready: Option<&Path>,
) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .args([
            "--exact",
            "worker",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ROLE_ENV, role)
        .env(LOCK_ENV, lock);
    if let Some(path) = sections {
        command.env(SECTIONS_ENV, path);
    }
    if let Some(path) = ready {
        command.env(READY_ENV, path);
    }
    command
}

/// The other processes' side; a plain test run skips it.
#[test]
#[ignore = "a worker: the tests below run it in their own processes"]
fn worker() {
    let Ok(role) = std::env::var(ROLE_ENV) else {
        return;
    };
    match role.as_str() {
        "sections" => {
            for _ in 0..ROUNDS {
                let section = gpu_lock::hold("worker");
                assert!(section.locked(), "{:?}", section.went_on());
                std::thread::sleep(WORK);
                drop(section);
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        "chain" => {
            let ready = std::env::var_os(READY_ENV).expect("a ready file");
            for at in 0..CHAIN {
                let section = gpu_lock::hold("a chain");
                assert!(section.locked(), "{:?}", section.went_on());
                if at == 0 {
                    std::fs::write(&ready, "held").expect("the ready file");
                }
                std::thread::sleep(CHAIN_WORK);
            }
        }
        "hold" => {
            let section = gpu_lock::hold("worker");
            assert!(section.locked(), "{:?}", section.went_on());
            let ready = std::env::var_os(READY_ENV).expect("a ready file");
            std::fs::write(ready, "held").expect("the ready file");
            // Killed by the test long before this ends.
            std::thread::sleep(Duration::from_mins(2));
            drop(section);
        }
        "pass" => {
            let section = gpu_lock::hold("a worker passing");
            assert!(
                matches!(section.went_on(), Some(WentOn::Stopped(_))),
                "{:?}",
                section.went_on()
            );
        }
        other => panic!("{ROLE_ENV}={other}: no such role"),
    }
}

/// Three processes each run twenty sections on one lock file: no two
/// processes' sections ever overlap, and each held the lock.
#[test]
fn sections_of_three_processes_never_overlap() {
    let dir = scratch("overlap");
    let (lock, record) = (dir.join("gpu.lock"), dir.join("sections"));
    let children: Vec<Child> = (0..PROCESSES)
        .map(|_| spawn("sections", &lock, Some(&record), None))
        .collect();
    // Every worker ends before any assertion: none is left running.
    let ended: Vec<bool> = children
        .into_iter()
        .map(|mut child| child.wait().is_ok_and(|status| status.success()))
        .collect();
    assert!(ended.iter().all(|&ok| ok), "a worker failed: {ended:?}");
    let read = sections(&std::fs::read_to_string(&record).expect("the record"));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(read.len(), PROCESSES * ROUNDS, "every section ended");
    assert!(
        read.iter().all(|section| section.locked),
        "each held the lock"
    );
    let pids: std::collections::BTreeSet<u32> = read.iter().map(|section| section.pid).collect();
    assert_eq!(pids.len(), PROCESSES, "three processes took turns");
    assert_eq!(overlaps(&read), 0, "sections of two processes ran at once");
}

/// Continues and kills a worker on every path out of a test, a failed
/// assertion's unwind included.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let pid = self.0.id().to_string();
        let _ = Command::new("kill").args(["-CONT", &pid]).status();
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A holder stopped with the lock (as a quiet fence stops a test process)
/// is passed at once, and once passed, never waited for again.
#[cfg(unix)]
#[test]
fn a_stopped_holder_is_passed_at_once_and_remembered() {
    let dir = scratch("stopped");
    let (lock, ready) = (dir.join("gpu.lock"), dir.join("ready"));
    let worker = holding(&lock, &ready);
    let pid = worker.0.id();
    let stopped = Command::new("kill")
        .args(["-STOP", &pid.to_string()])
        .status()
        .expect("kill runs");
    assert!(stopped.success(), "the worker stopped");
    let passing = Instant::now();
    let first: GpuSection = hold_at(&lock, "a stopped holder", Duration::from_secs(20));
    let took = passing.elapsed();
    let second = hold_at(&lock, "a stopped holder again", Duration::from_secs(20));
    // Another process, on the machine's lock (here `LOCK_ENV`'s), passes it
    // too, and says so on its stderr.
    let passing = worker_command("pass", &lock, None, None)
        .output()
        .expect("a passing worker");
    drop(worker);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!first.locked(), "the stopped worker still holds the lock");
    assert!(
        matches!(first.went_on(), Some(WentOn::Stopped(Holder { pid: holder, .. })) if *holder == pid),
        "went on past the stopped worker, pid {pid}: {:?}",
        first.went_on()
    );
    assert!(
        took < Duration::from_secs(10),
        "passed at once, not after {took:?}"
    );
    let said = String::from_utf8_lossy(&passing.stderr);
    assert!(passing.status.success(), "the passing worker: {said}");
    assert!(
        said.contains(&format!(
            "GPU-LOCK(kui-test-support): a worker passing: went on without {}: its holder pid \
             {pid} (started ",
            lock.display()
        )) && said.contains(") is stopped"),
        "its GPU-LOCK line: {said}"
    );
    assert!(
        matches!(second.went_on(), Some(WentOn::Remembered(Holder { pid: holder, .. })) if *holder == pid),
        "the second section remembers the worker: {:?}",
        second.went_on()
    );
}

/// Starts a `hold` worker on `lock` and waits until it holds it.
fn holding(lock: &Path, ready: &Path) -> Reaped {
    holding_as("hold", lock, ready)
}

/// Starts a `role` worker on `lock` and waits until it holds it.
fn holding_as(role: &str, lock: &Path, ready: &Path) -> Reaped {
    let worker = Reaped(spawn(role, lock, None, Some(ready)));
    let started = Instant::now();
    while !ready.exists() {
        assert!(
            started.elapsed() < Duration::from_mins(1),
            "the worker never held the lock"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    worker
}

/// A holder that runs is waited for; past the wait's bound, the section
/// goes on without the lock, and takes it once the holder is gone.
#[test]
fn a_wait_past_its_bound_goes_on_without_the_lock() {
    let dir = scratch("bound");
    let (lock, ready) = (dir.join("gpu.lock"), dir.join("ready"));
    let worker = holding(&lock, &ready);
    let started = Instant::now();
    let waited = hold_at(&lock, "a waiter", Duration::from_millis(300));
    let took = started.elapsed();
    drop(worker);
    let after = hold_at(&lock, "after the holder", Duration::from_mins(1));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!waited.locked());
    assert!(
        matches!(waited.went_on(), Some(WentOn::Waited(_))),
        "{:?}",
        waited.went_on()
    );
    assert!(took >= Duration::from_millis(300), "it waited, {took:?}");
    assert!(
        after.locked(),
        "the lock is free once its holder is gone: {:?}",
        after.went_on()
    );
}

/// A section taken while another of the same process holds the lock
/// shares the hold, at once; the lock goes when the last of them drops.
#[test]
fn sections_of_one_process_share_its_hold() {
    let dir = scratch("shared");
    let lock = dir.join("gpu.lock");
    let first = hold_at(&lock, "the first", Duration::ZERO);
    let second = hold_at(&lock, "the second", Duration::ZERO);
    assert!(first.locked() && second.locked(), "{:?}", second.went_on());
    drop(first);
    let other = std::fs::File::open(&lock).expect("the lock file");
    assert!(
        other.try_lock().is_err(),
        "the second section still holds it"
    );
    drop(second);
    assert!(other.try_lock().is_ok(), "the last section let it go");
    drop(other);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A process that takes sections back to back (letting go for an instant
/// between them) gives a waiter its turn: the waiter holds the lock long
/// before the chain's 5 s end, not after it.
#[test]
fn a_chain_of_sections_gives_a_waiter_its_turn() {
    let dir = scratch("turns");
    let (lock, ready) = (dir.join("gpu.lock"), dir.join("ready"));
    let chain = holding_as("chain", &lock, &ready);
    std::thread::sleep(Duration::from_millis(200));
    let started = Instant::now();
    let section = hold_at(&lock, "a waiter", Duration::from_mins(1));
    let took = started.elapsed();
    let locked = section.locked();
    drop(section);
    drop(chain);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(locked, "the waiter went on without the lock");
    assert!(
        took < Duration::from_secs(2),
        "the waiter had its turn only after {took:?}, of a chain of {:?}",
        CHAIN_WORK * CHAIN
    );
}

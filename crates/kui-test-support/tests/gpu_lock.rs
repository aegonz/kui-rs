//! The GPU section's lock across processes: this test binary runs copies
//! of itself as the other processes ([`worker`]).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant, SystemTime};

use kui_test_support::child;
use kui_test_support::gpu_lock::{
    self, GpuSection, Holder, LOCK_ENV, SECTIONS_ENV, WentOn, hold_at, overlaps, sections,
};

/// What a [`worker`] copy does: `sections`, `hold`, `pass`, `wait` or
/// `chain`.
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
/// It lets go for well under a millisecond between them: a waiter that
/// only tried every 50 ms would land in one by chance, rarely (in about
/// one run in ten of a copy without the turns, on a loaded machine).
const CHAIN: usize = 50;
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
        "wait" => {
            let section = hold_at(
                &gpu_lock::lock_path(),
                "a worker waiting",
                Duration::from_millis(300),
            );
            assert!(
                !section.locked() && matches!(section.went_on(), Some(WentOn::Waited(_))),
                "the waiter went past a live holder: {:?}",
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
    // A section that waited would go on as `Waited`, after the 20 s: the
    // reason, not the wall clock, says it went on at once (a quiet fence
    // may stop this test too).
    let first: GpuSection = hold_at(&lock, "a stopped holder", Duration::from_secs(20));
    let second = hold_at(&lock, "a stopped holder again", Duration::from_secs(20));
    // Another process, on the machine's lock (here `LOCK_ENV`'s), passes it
    // too, and says so on its stderr.
    let passing =
        child::output(&mut worker_command("pass", &lock, None, None)).expect("a passing worker");
    drop(worker);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!first.locked(), "the stopped worker still holds the lock");
    assert!(
        matches!(first.went_on(), Some(WentOn::Stopped(Holder { pid: holder, .. })) if *holder == pid),
        "went on past the stopped worker, pid {pid}: {:?}",
        first.went_on()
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
    holding_as("hold", lock, ready, None)
}

/// Starts a `role` worker on `lock`, its sections recorded in `sections`
/// when given, and waits until it holds the lock.
fn holding_as(role: &str, lock: &Path, ready: &Path, sections: Option<&Path>) -> Reaped {
    held(Reaped(spawn(role, lock, sections, Some(ready))), ready)
}

/// Waits until `worker` holds its lock, as its `ready` file says.
fn held(mut worker: Reaped, ready: &Path) -> Reaped {
    // Counted in polls, not the wall clock: a quiet fence may stop this
    // test. 6,000 polls of 10 ms: a minute awake, at least.
    for _ in 0..6_000 {
        if ready.exists() {
            return worker;
        }
        if let Ok(Some(status)) = worker.0.try_wait() {
            panic!("the worker ended before it held the lock: {status}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the worker never held the lock");
}

/// A locale and zone unlike any machine's own: a zone 14 hours ahead of
/// UTC, and French.
const ELSEWHERE: [(&str, &str); 3] = [
    ("TZ", "UTC-14"),
    ("LANG", "fr_FR.UTF-8"),
    ("LC_ALL", "fr_FR.UTF-8"),
];

/// A `hold` worker on `lock` in [`ELSEWHERE`]'s locale and zone, once it
/// holds the lock.
fn holding_elsewhere(lock: &Path, ready: &Path) -> Reaped {
    let mut command = worker_command("hold", lock, None, Some(ready));
    command.envs(ELSEWHERE);
    held(Reaped(command.spawn().expect("a worker process")), ready)
}

/// `pid`'s start as `ps -o lstart=` reads it in [`ELSEWHERE`]'s locale
/// and zone, its words one space apart.
fn start_elsewhere(pid: u32) -> String {
    let read = child::output(
        Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .envs(ELSEWHERE),
    )
    .expect("ps runs");
    String::from_utf8_lossy(&read.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A holder that runs in another locale and zone is waited for, as any
/// holder that runs: the start it wrote on its record's second line and
/// the one its waiter reads are the same text ([`ELSEWHERE`] on its side,
/// this test's own on the waiter's).
#[test]
fn a_holder_in_another_locale_and_zone_is_waited_for() {
    let dir = scratch("locale");
    let (lock, ready) = (dir.join("gpu.lock"), dir.join("ready"));
    let worker = holding_elsewhere(&lock, &ready);
    let waited = hold_at(
        &lock,
        "a waiter in its own zone",
        Duration::from_millis(300),
    );
    drop(worker);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        !waited.locked() && matches!(waited.went_on(), Some(WentOn::Waited(_))),
        "the waiter went past a live holder in another locale and zone: {:?}",
        waited.went_on()
    );
}

/// A live holder of an older build, which wrote one line, its start in its
/// own locale and zone, is waited for by a waiter in the same locale and
/// zone (both in [`ELSEWHERE`], so the line cannot read as the C-locale,
/// UTC start by chance): the record is rewritten as such a holder writes
/// it.
#[test]
fn an_older_build_s_holder_is_waited_for() {
    let dir = scratch("older");
    let (lock, ready) = (dir.join("gpu.lock"), dir.join("ready"));
    let worker = holding_elsewhere(&lock, &ready);
    let pid = worker.0.id();
    let start = start_elsewhere(pid);
    assert!(!start.is_empty(), "ps read the worker's start");
    std::fs::write(&lock, format!("{pid} {start}\n")).expect("rewrite the record");
    let waiter = child::output(worker_command("wait", &lock, None, None).envs(ELSEWHERE))
        .expect("a waiting worker");
    drop(worker);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        waiter.status.success(),
        "the waiter went past a live holder of an older build: {}{}",
        String::from_utf8_lossy(&waiter.stdout),
        String::from_utf8_lossy(&waiter.stderr)
    );
}

/// A waiter of an older build (a72a26061's: it reads the record's first
/// line only, and `ps` in its own locale and zone) still reads a live
/// holder of this build as running when the two share a locale and zone:
/// here [`ELSEWHERE`], so a first line written in the C locale and UTC
/// cannot match by chance.
#[test]
fn an_older_build_s_waiter_waits_for_a_holder_of_this_one() {
    let dir = scratch("older-waiter");
    let (lock, ready) = (dir.join("gpu.lock"), dir.join("ready"));
    let worker = holding_elsewhere(&lock, &ready);
    let record = std::fs::read_to_string(&lock).expect("the record");
    let read = child::output(
        Command::new("ps")
            .args(["-o", "stat=,lstart=", "-p", &worker.0.id().to_string()])
            .envs(ELSEWHERE),
    )
    .expect("ps runs");
    drop(worker);
    let _ = std::fs::remove_dir_all(&dir);
    // The older build's parse_holder and state_in, as they were.
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (pid, start) = record
        .lines()
        .next()
        .and_then(|line| line.split_once(' '))
        .expect("a first line, `<pid> <start>`");
    let line = String::from_utf8_lossy(&read.stdout);
    let (flags, read_start) = line
        .trim()
        .split_once(char::is_whitespace)
        .expect("ps read the live worker");
    assert!(
        words(read_start) == words(start) && !flags.contains('T'),
        "an older waiter reads the live holder pid {pid} as gone or stopped: it wrote {start:?}, \
         ps reads {line:?}"
    );
}

/// Puts a `ps` of the test's own in `dir`, a shell script that runs `body`,
/// and names it first on `command`'s `PATH`.
#[cfg(unix)]
fn with_a_ps(command: &mut Command, dir: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    let ps = dir.join("ps");
    std::fs::write(&ps, format!("#!/bin/sh\n{body}\n")).expect("the ps script");
    std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o755)).expect("its mode");
    command.env("PATH", format!("{}:/usr/bin:/bin", dir.display()));
}

/// The sleepers whose pids the file `pids` names, killed on every path out
/// of a test, and the test's directory `dir`, removed after them.
#[cfg(unix)]
struct Sleepers {
    pids: PathBuf,
    dir: PathBuf,
}

#[cfg(unix)]
impl Drop for Sleepers {
    fn drop(&mut self) {
        let pids = std::fs::read_to_string(&self.pids).unwrap_or_default();
        let _ = Command::new("kill").args(pids.split_whitespace()).status();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A `ps` whose output another process holds open is read all the same: a
/// worker takes the lock, its own start on record, while each `ps` it ran
/// has left a sleeper that holds its output. The sleeper stands in for
/// another thread's child that inherited a pipe's writing end. Through a
/// pipe, each of the two reads would last the sleeper's two minutes, and
/// [`held`] gives up after about one.
#[cfg(unix)]
#[test]
fn a_ps_whose_output_is_held_open_is_read() {
    let dir = scratch("held-open");
    let (lock, ready) = (dir.join("gpu.lock"), dir.join("ready"));
    let sleepers = Sleepers {
        pids: dir.join("sleepers"),
        dir: dir.clone(),
    };
    let mut command = worker_command("hold", &lock, None, Some(&ready));
    let left_behind = format!("sleep 120 &\necho $! >> \"{}\"", sleepers.pids.display());
    with_a_ps(
        &mut command,
        &dir,
        &format!("{left_behind}\nexec /bin/ps \"$@\""),
    );
    let worker = held(Reaped(command.spawn().expect("a worker process")), &ready);
    let record = std::fs::read_to_string(&lock).expect("the record");
    let left = std::fs::read_to_string(&sleepers.pids).expect("the sleepers' pids");
    drop(worker);
    drop(sleepers);
    assert!(
        left.lines().count() >= 2,
        "each of the worker's two reads of its start left a sleeper: {left:?}"
    );
    assert!(
        !record.contains('?') && record.lines().count() == 2,
        "the worker read its start: {record:?}"
    );
}

/// A `ps` that ends well and says nothing, as one that could not write its
/// output to a full disk does, names no holder gone: the waiter waits.
#[cfg(unix)]
#[test]
fn a_ps_that_says_nothing_names_no_holder_gone() {
    let dir = scratch("silent");
    let (lock, ready) = (dir.join("gpu.lock"), dir.join("ready"));
    let worker = holding(&lock, &ready);
    let mut command = worker_command("wait", &lock, None, None);
    with_a_ps(&mut command, &dir, "exit 0");
    let waiter = child::output(&mut command).expect("a waiting worker");
    drop(worker);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        waiter.status.success(),
        "the waiter went past a live holder: {}{}",
        String::from_utf8_lossy(&waiter.stdout),
        String::from_utf8_lossy(&waiter.stderr)
    );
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
/// between them) gives a waiter its turn: the waiter holds the lock while
/// most of the chain's sections are still to run, not at its end. Counted
/// in the chain's sections, not the wall clock: a quiet fence stops both
/// processes alike.
#[test]
fn a_chain_of_sections_gives_a_waiter_its_turn() {
    let dir = scratch("turns");
    let (lock, ready, record) = (
        dir.join("gpu.lock"),
        dir.join("ready"),
        dir.join("sections"),
    );
    let chain = holding_as("chain", &lock, &ready, Some(&record));
    std::thread::sleep(Duration::from_millis(200));
    let section = hold_at(&lock, "a waiter", Duration::from_mins(1));
    // Each of the chain's sections writes its line before it lets go.
    let before = std::fs::read_to_string(&record).map_or(0, |text| sections(&text).len());
    let locked = section.locked();
    drop(section);
    drop(chain);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(locked, "the waiter went on without the lock");
    assert!(
        before < CHAIN / 2,
        "the waiter had its turn only after {before} of the chain's {CHAIN} sections"
    );
}

/// A process that takes the lock afresh while another process's waiter
/// has written itself beside it within [`gpu_lock::YIELD`] waits for that
/// waiter first, for [`gpu_lock::YIELD`] at most: here all of it, as this
/// waiter never takes the lock. Its file's time is ahead of the clock, so
/// it reads as just written through the whole turn. Without the turn the
/// chain test's waiter could still get in by chance; this one cannot. The
/// turn went unused, so its entry is gone after it: the next take does not
/// wait for it again.
#[test]
fn a_fresh_take_waits_for_a_waiter_beside_the_lock_first() {
    let dir = scratch("yield");
    let (lock, waiting) = (dir.join("gpu.lock"), dir.join("gpu.lock.waiting"));
    // Pid 1 (launchd) never runs this test.
    std::fs::write(&waiting, "1").expect("the waiting file");
    std::fs::File::options()
        .write(true)
        .open(&waiting)
        .and_then(|file| file.set_modified(SystemTime::now() + Duration::from_mins(1)))
        .expect("the waiting file's time");
    let started = Instant::now();
    let section = hold_at(&lock, "after a waiter", Duration::ZERO);
    let took = started.elapsed();
    let locked = section.locked();
    let entry_left = waiting.exists();
    drop(section);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(locked, "the lock was free: {took:?}");
    assert!(
        took >= gpu_lock::YIELD,
        "the fresh take waited {took:?} for the waiter, not its turn of {:?}",
        gpu_lock::YIELD
    );
    assert!(!entry_left, "the unused turn's entry stayed");
}

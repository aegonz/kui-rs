//! The tests' seam under every file-system call (built for tests only):
//! it records the calls made in a folder, fails or crashes a chosen one,
//! and can skip the syncs. Each rule names a folder, so tests running side
//! by side never see each other's rules.

use std::io;
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use crate::fs::Op;

/// One call the seam saw: the operation, the file names involved, and
/// when.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    pub(crate) op: Op,
    /// The file's name in the folder (the folder itself is `"."`).
    pub(crate) name: String,
    /// A rename's or a link's target name.
    pub(crate) to: Option<String>,
    pub(crate) at: Instant,
    /// The thread that made it.
    pub(crate) thread: ThreadId,
}

impl Call {
    /// The call as `"Op name"` or `"Op name -> to"`, for comparing lists.
    pub(crate) fn brief(&self) -> String {
        match &self.to {
            Some(to) => format!("{:?} {} -> {to}", self.op, self.name),
            None => format!("{:?} {}", self.op, self.name),
        }
    }
}

/// What a rule does to the call it picks.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Fault {
    /// The call fails with this OS error number, and does nothing.
    Error(i32),
    /// The process "dies" here: a panic carrying [`CrashPoint`], before
    /// the call, with no clean-up after it.
    Crash,
    /// The call waits at the gate until the test opens it, then is made.
    Hold(&'static Gate),
}

/// Where a [`Fault::Hold`] call waits: the test sees it arrive, then lets
/// it go. One use.
#[derive(Debug)]
pub(crate) struct Gate {
    /// Whether a call arrived, and whether the gate is open.
    state: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new((false, false)),
            changed: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, (bool, bool)> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hold(&self) {
        let mut state = self.state();
        state.0 = true;
        self.changed.notify_all();
        while !state.1 {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Whether a call arrived within `limit` of running time
    /// ([`crate::tests::time::Running`]): the wait is made in short slices,
    /// so a run stopped while it waits counts little of the stop, and a
    /// call that never comes still runs it out.
    pub(crate) fn arrived(&self, limit: Duration) -> bool {
        crate::tests::time::until(limit, || {
            let state = self.state();
            let (state, _) = self
                .changed
                .wait_timeout_while(state, Duration::from_millis(5), |state| !state.0)
                .unwrap_or_else(PoisonError::into_inner);
            state.0
        })
    }

    /// Lets the held call go, and any later one.
    pub(crate) fn open(&self) {
        self.state().1 = true;
        self.changed.notify_all();
    }

    /// Opens the gate when dropped, so a test that fails part way never
    /// leaves the save thread held for the tests after it.
    pub(crate) fn opened_on_drop(&'static self) -> Opens {
        Opens(self)
    }
}

/// Opens its gate when dropped.
pub(crate) struct Opens(&'static Gate);

impl Drop for Opens {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// The payload of a crash point's panic.
#[derive(Debug)]
pub(crate) struct CrashPoint;

struct Rule {
    dir: PathBuf,
    op: Op,
    /// Calls of `op` to let through before the one the rule picks.
    skip: usize,
    fault: Fault,
    /// Picks every call from `skip` on, not just one.
    always: bool,
}

#[derive(Default)]
struct Seam {
    recording: Vec<(PathBuf, Vec<Call>)>,
    rules: Vec<Rule>,
    no_sync: Vec<PathBuf>,
}

static SEAM: Mutex<Seam> = Mutex::new(Seam {
    recording: Vec::new(),
    rules: Vec::new(),
    no_sync: Vec::new(),
});

fn seam() -> MutexGuard<'static, Seam> {
    SEAM.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A test folder as the store sees it: canonical, so `/var` on macOS reads
/// as `/private/var`. The folder must exist.
pub(crate) fn canonical(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("make the test folder");
    std::fs::canonicalize(dir).expect("canonical test folder")
}

fn name_in(dir: &Path, path: &Path) -> String {
    path.strip_prefix(dir).map_or_else(
        |_| path.display().to_string(),
        |rest| {
            if rest.as_os_str().is_empty() {
                ".".to_owned()
            } else {
                rest.display().to_string()
            }
        },
    )
}

/// Called first by every call in `fs`. `Ok(true)` asks a sync to do
/// nothing (the no-sync mode); an error is the injected fault.
pub(crate) fn enter(op: Op, path: &Path, to: Option<&Path>) -> io::Result<bool> {
    let mut seam = seam();
    for (dir, calls) in &mut seam.recording {
        if path.starts_with(&*dir) {
            calls.push(Call {
                op,
                name: name_in(dir, path),
                to: to.map(|to| name_in(dir, to)),
                at: Instant::now(),
                thread: thread::current().id(),
            });
        }
    }
    let mut fault = None;
    for rule in &mut seam.rules {
        if rule.op != op || !path.starts_with(&rule.dir) {
            continue;
        }
        if rule.skip > 0 {
            rule.skip -= 1;
        } else if fault.is_none() {
            fault = Some(rule.fault);
            if !rule.always {
                // Spent: it picks no later call.
                rule.skip = usize::MAX;
            }
        }
    }
    let skip_sync = matches!(
        op,
        Op::SyncFull | Op::SyncBarrier | Op::SyncFolder | Op::SyncPlain
    ) && seam.no_sync.iter().any(|dir| path.starts_with(dir));
    drop(seam);
    match fault {
        Some(Fault::Error(code)) => Err(io::Error::from_raw_os_error(code)),
        Some(Fault::Crash) => panic::panic_any(CrashPoint),
        Some(Fault::Hold(gate)) => {
            gate.hold();
            Ok(skip_sync)
        }
        None => Ok(skip_sync),
    }
}

/// Records every call made under `dir` until the recorder drops.
pub(crate) struct Recorder(PathBuf);

impl Recorder {
    pub(crate) fn new(dir: &Path) -> Self {
        let dir = canonical(dir);
        seam().recording.push((dir.clone(), Vec::new()));
        Self(dir)
    }

    /// The calls recorded so far, which are cleared.
    pub(crate) fn take(&self) -> Vec<Call> {
        let mut seam = seam();
        seam.recording
            .iter_mut()
            .find(|(dir, _)| *dir == self.0)
            .map(|(_, calls)| std::mem::take(calls))
            .unwrap_or_default()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        seam().recording.retain(|(dir, _)| *dir != self.0);
    }
}

/// Rules for one folder, removed when this drops.
pub(crate) struct Faults(PathBuf);

impl Faults {
    pub(crate) fn new(dir: &Path) -> Self {
        Self(canonical(dir))
    }

    /// The call of `op` after `skip` others, in this folder, gets `fault`.
    pub(crate) fn once(&self, op: Op, skip: usize, fault: Fault) -> &Self {
        self.push(op, skip, fault, false)
    }

    /// Every call of `op` in this folder gets `fault`.
    pub(crate) fn always(&self, op: Op, fault: Fault) -> &Self {
        self.push(op, 0, fault, true)
    }

    /// Syncs in this folder do nothing (a kill, not a power loss, is what
    /// such a test models: the page cache survives it).
    pub(crate) fn no_sync(&self) -> &Self {
        seam().no_sync.push(self.0.clone());
        self
    }

    /// Removes this folder's rules.
    pub(crate) fn clear(&self) {
        let mut seam = seam();
        seam.rules.retain(|rule| rule.dir != self.0);
        seam.no_sync.retain(|dir| *dir != self.0);
    }

    fn push(&self, op: Op, skip: usize, fault: Fault, always: bool) -> &Self {
        seam().rules.push(Rule {
            dir: self.0.clone(),
            op,
            skip,
            fault,
            always,
        });
        self
    }
}

impl Drop for Faults {
    fn drop(&mut self) {
        self.clear();
    }
}

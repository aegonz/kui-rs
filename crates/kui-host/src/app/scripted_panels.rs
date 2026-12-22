//! The panels' fake (host-seam note §4 (e)): scripted picks, for headless
//! tests. The fake host's running mode answers each open or save panel
//! with the next scripted pick (`FakeHost::panels`), or the user's Cancel
//! when none is scripted; a test that holds its requests answers them with
//! [`ScriptedPanels::answer`].
//!
//! **Where the fake and the system host differ.** The fake applies only the
//! request's own check (`HostRequest::check`). The differences, and what
//! narrows each:
//! - **What a panel offers**: the fake gives any path that is scripted, also
//!   one whose ending is not among the panel's types, and a folder from a
//!   panel for files; the system host offers or takes neither.
//! - **A window that is closing or has gone**: the system host answers
//!   `NoWindow` for a panel on it; the fake never does.
//! - **A second sheet on one window**, from another call: the system host
//!   answers it `Busy` while the first shows. The fake host's held mode
//!   answers it `Busy` too, while the first is held; its running mode
//!   answers each panel as it arrives, so no two ever show at once.
//! - **Activation**: a free-standing panel (from a `HostHandle`) may show
//!   behind the active app on the system host, and its answer then waits
//!   for the user; the running fake answers it at once (the held fake
//!   holds it like any other).

use std::collections::VecDeque;
use std::path::PathBuf;

use kui_types::files::{FileRef, Files};
use kui_types::host::{HostError, HostJob, HostReply, HostRequest};
use parking_lot::Mutex;

use crate::app::services::panels::{Outcome, reply};

/// What the next panels answer, in order: picks, or a Cancel.
///
/// An open panel answers a scripted pick's files, only the first when it did
/// not ask for several; a save panel the first, and `Lost` for a pick of
/// none, as the system host does. A Cancel, or
/// nothing scripted, answers as the user's Cancel does.
#[derive(Debug, Default)]
pub struct ScriptedPanels {
    /// `None`: a Cancel.
    next: Mutex<VecDeque<Option<Files>>>,
}

impl ScriptedPanels {
    /// Panels with nothing scripted: each answers as a Cancel.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The next panel picks the files at `paths`.
    pub fn pick(&self, paths: impl IntoIterator<Item = impl Into<PathBuf>>) {
        self.pick_files(paths.into_iter().map(FileRef::at).collect());
    }

    /// The next panel picks `files`, some of them refused.
    pub fn pick_files(&self, files: Files) {
        self.next.lock().push_back(Some(files));
    }

    /// The next panel is cancelled.
    pub fn cancel(&self) {
        self.next.lock().push_back(None);
    }

    /// How many answers are scripted and not yet given.
    #[must_use]
    pub fn left(&self) -> usize {
        self.next.lock().len()
    }

    /// Answer `request`, a panel, with the next scripted pick, after its
    /// check, as the process executor would.
    ///
    /// # Errors
    ///
    /// The check's `Invalid`; `Unsupported` for a request that is not a
    /// panel; nothing scripted is used for either. `Lost` for a save panel
    /// whose scripted pick holds no file.
    pub fn run(&self, request: &HostRequest) -> Result<HostReply, HostError> {
        let several = match request {
            HostRequest::OpenPanel(open) => open.multiple,
            HostRequest::SavePanel(_) => false,
            _ => return Err(HostError::Unsupported),
        };
        request.check()?;
        let picked = self.next.lock().pop_front().flatten();
        let outcome = picked.map_or(Outcome::Cancelled, |mut files| {
            if !several {
                files.files.truncate(1);
            }
            Outcome::Picked(files)
        });
        reply(request, outcome)
    }

    /// Answer a held job: a panel from the script; any other request
    /// `Unsupported`. A cancel answers nothing (it carries no sink).
    pub fn answer(&self, job: HostJob) {
        let result = self.run(&job.request);
        job.answer(result);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use kui_types::files::{Opened, Saved};

    use kui_types::host::{Activate, OpenPanel, ReplySink, SavePanel};

    use super::*;

    type Log = Arc<StdMutex<Vec<Result<HostReply, HostError>>>>;

    struct Record(Log);

    impl ReplySink for Record {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            self.0.lock().unwrap().push(result);
        }
    }

    fn job(log: &Log, request: impl Into<HostRequest>) -> HostJob {
        HostJob::new(request.into(), Some(Box::new(Record(Arc::clone(log)))))
    }

    /// Picks answer in order, an open panel all of them and a save panel
    /// the first; a Cancel, and nothing scripted, answer as a Cancel.
    #[test]
    fn scripted_picks_answer_in_order() {
        let panels = ScriptedPanels::new();
        let log = Log::default();
        panels.pick(["/tmp/a.csv", "/tmp/b.csv"]);
        panels.pick(["/tmp/c.csv", "/tmp/d.csv"]);
        panels.cancel();
        panels.cancel();
        let some = Files {
            refused: 2,
            ..Files::default()
        };
        panels.pick_files(some.clone());
        panels.pick_files(some.clone());
        panels.pick(["/tmp/e.csv", "/tmp/f.csv"]);
        assert_eq!(panels.left(), 7);
        panels.answer(job(&log, OpenPanel::files().multiple()));
        panels.answer(job(&log, SavePanel::new()));
        // The seventh pick has two files, and this panel takes one.
        for _ in 0..3 {
            panels.answer(job(&log, OpenPanel::files()));
            panels.answer(job(&log, SavePanel::new()));
        }
        panels.answer(job(&log, OpenPanel::files()));
        assert_eq!(
            *log.lock().unwrap(),
            [
                Ok(HostReply::Opened(Opened::Files(
                    ["/tmp/a.csv", "/tmp/b.csv"]
                        .map(FileRef::at)
                        .into_iter()
                        .collect()
                ))),
                Ok(HostReply::Saved(Saved::File(FileRef::at("/tmp/c.csv")))),
                Ok(HostReply::Opened(Opened::Cancelled)),
                Ok(HostReply::Saved(Saved::Cancelled)),
                Ok(HostReply::Opened(Opened::Files(some))),
                Err(HostError::Lost),
                Ok(HostReply::Opened(Opened::Files(Files::from_iter([
                    FileRef::at("/tmp/e.csv")
                ])))),
                Ok(HostReply::Saved(Saved::Cancelled)),
                Ok(HostReply::Opened(Opened::Cancelled)),
            ]
        );
        assert_eq!(panels.left(), 0);
    }

    /// The request's check runs first and uses no script; a request of
    /// another service is not the panels'.
    #[test]
    fn it_checks_first_and_answers_only_panels() {
        let panels = ScriptedPanels::new();
        let log = Log::default();
        panels.pick(["/tmp/a"]);
        panels.answer(job(&log, SavePanel::new().named("a/b")));
        panels.answer(job(&log, Activate));
        assert_eq!(
            *log.lock().unwrap(),
            [
                Err(HostError::Invalid("the name holds a '/'")),
                Err(HostError::Unsupported),
            ]
        );
        assert_eq!(panels.left(), 1, "the pick waits for a panel");
    }
}

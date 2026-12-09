//! The panels' fake (host-seam note §4 (e)): scripted picks, for headless
//! tests. The fake host's running mode answers each open or save panel
//! with the next scripted pick (`FakeHost::panels`), or the user's Cancel
//! when none is scripted; a test that holds its requests answers them with
//! [`ScriptedPanels::answer`].

use std::collections::VecDeque;
use std::path::PathBuf;

use kui_types::host::{HostError, HostJob, HostReply, HostRequest};
use parking_lot::Mutex;

/// What the next panels answer, in order: picks, or a Cancel.
///
/// An open panel answers a scripted pick's paths; a save panel its first
/// path (none: `None`). A Cancel, or nothing scripted, answers as the
/// user's Cancel does: an empty list, or `None`.
#[derive(Debug, Default)]
pub struct ScriptedPanels {
    /// `None`: a Cancel.
    next: Mutex<VecDeque<Option<Vec<PathBuf>>>>,
}

impl ScriptedPanels {
    /// Panels with nothing scripted: each answers as a Cancel.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The next panel picks `paths`.
    pub fn pick(&self, paths: impl IntoIterator<Item = impl Into<PathBuf>>) {
        self.next
            .lock()
            .push_back(Some(paths.into_iter().map(Into::into).collect()));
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
    /// panel (nothing scripted is used).
    pub fn run(&self, request: &HostRequest) -> Result<HostReply, HostError> {
        let open = match request {
            HostRequest::OpenPanel(_) => true,
            HostRequest::SavePanel(_) => false,
            _ => return Err(HostError::Unsupported),
        };
        request.check()?;
        let picked = self.next.lock().pop_front().flatten();
        Ok(match (open, picked) {
            (true, picked) => HostReply::Paths(picked.unwrap_or_default()),
            (false, picked) => HostReply::Path(picked.and_then(|paths| paths.into_iter().next())),
        })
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
    /// the first; a Cancel, and nothing scripted, answer empty.
    #[test]
    fn scripted_picks_answer_in_order() {
        let panels = ScriptedPanels::new();
        let log = Log::default();
        panels.pick(["/tmp/a.csv", "/tmp/b.csv"]);
        panels.pick(["/tmp/c.csv", "/tmp/d.csv"]);
        panels.cancel();
        panels.cancel();
        assert_eq!(panels.left(), 4);
        panels.answer(job(&log, OpenPanel::files().multiple()));
        panels.answer(job(&log, SavePanel::new()));
        panels.answer(job(&log, OpenPanel::files()));
        panels.answer(job(&log, SavePanel::new()));
        panels.answer(job(&log, OpenPanel::files()));
        panels.answer(job(&log, SavePanel::new()));
        assert_eq!(
            *log.lock().unwrap(),
            [
                Ok(HostReply::Paths(vec![
                    PathBuf::from("/tmp/a.csv"),
                    PathBuf::from("/tmp/b.csv")
                ])),
                Ok(HostReply::Path(Some(PathBuf::from("/tmp/c.csv")))),
                Ok(HostReply::Paths(Vec::new())),
                Ok(HostReply::Path(None)),
                Ok(HostReply::Paths(Vec::new())),
                Ok(HostReply::Path(None)),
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

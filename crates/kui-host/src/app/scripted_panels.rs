//! The panels' fake (host-seam note §4 (e)): scripted picks, for headless
//! tests. The fake host's running mode answers each open or save panel
//! with the next scripted pick (`FakeHost::panels`), or the user's Cancel
//! when none is scripted; a test that holds its requests answers them with
//! [`ScriptedPanels::answer`].
//!
//! **Where the fake and the system host differ.** By default the fake
//! applies only the request's own check (`HostRequest::check`); the
//! differences that remain, and what narrows each:
//! - **A type the system cannot make**: a compound extension (`tar.gz`) or
//!   an identifier neither the system nor the app's Info.plist declares
//!   (`com.example.layout` from a bare binary). The system host answers
//!   `Invalid` and shows nothing; the fake answers the script, unless the
//!   test names the type with [`ScriptedPanels::refuse_type`]. An app's
//!   own format is best given as its one-part extension.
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
    /// The types a panel is refused for ([`Self::refuse_type`]), as given.
    refused: Mutex<Vec<String>>,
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

    /// From now on, a panel that names `kind` among its types answers
    /// `Invalid` and uses no scripted pick, as the system host answers a
    /// type it cannot make (a compound extension, an undeclared
    /// identifier). Types compare as the system host reads them: trimmed,
    /// an extension's leading dot dropped (`.csv` is `csv`), and ASCII case
    /// ignored, as the system's type lookup ignores it.
    pub fn refuse_type(&self, kind: impl Into<String>) {
        self.refused.lock().push(kind.into());
    }

    /// Whether `request`, a panel, names a type [`Self::refuse_type`]
    /// refused: the system host's answer for it, `Invalid`.
    ///
    /// # Errors
    ///
    /// `Invalid` for a refused type.
    pub(crate) fn refuses(&self, request: &HostRequest) -> Result<(), HostError> {
        let types = match request {
            HostRequest::OpenPanel(panel) => &panel.types,
            HostRequest::SavePanel(panel) => &panel.types,
            _ => return Ok(()),
        };
        let refused = self.refused.lock();
        if refused.is_empty() {
            return Ok(());
        }
        fn bare(kind: &str) -> &str {
            kind.trim().trim_start_matches('.')
        }
        if types.iter().any(|kind| {
            refused
                .iter()
                .any(|no| bare(no).eq_ignore_ascii_case(bare(kind)))
        }) {
            return Err(HostError::Invalid("a type names no file type"));
        }
        Ok(())
    }

    /// How many answers are scripted and not yet given.
    #[must_use]
    pub fn left(&self) -> usize {
        self.next.lock().len()
    }

    /// Answer `request`, a panel, with the next scripted pick, after its
    /// check and the refused types ([`Self::refuse_type`]), as the process
    /// executor would.
    ///
    /// # Errors
    ///
    /// The check's `Invalid`, or a refused type's; `Unsupported` for a
    /// request that is not a panel. Nothing scripted is used for any.
    pub fn run(&self, request: &HostRequest) -> Result<HostReply, HostError> {
        let open = match request {
            HostRequest::OpenPanel(_) => true,
            HostRequest::SavePanel(_) => false,
            _ => return Err(HostError::Unsupported),
        };
        request.check()?;
        self.refuses(request)?;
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

    /// A refused type answers `Invalid` and uses no pick, in an open or a
    /// save panel's list, with or without a leading dot, in any case; a panel naming
    /// only other types answers the script.
    #[test]
    fn a_refused_type_answers_invalid_and_uses_no_pick() {
        let panels = ScriptedPanels::new();
        let log = Log::default();
        panels.pick(["/tmp/a.layout"]);
        panels.refuse_type("com.example.layout");
        panels.refuse_type(".tar.gz");
        panels.answer(job(
            &log,
            OpenPanel::files().of_types(["csv", "com.example.layout"]),
        ));
        panels.answer(job(&log, SavePanel::new().of_types([" TAR.gz"])));
        assert_eq!(panels.left(), 1, "no pick used");
        panels.answer(job(&log, SavePanel::new().of_types(["layout", "gz"])));
        let invalid = HostError::Invalid("a type names no file type");
        assert_eq!(
            *log.lock().unwrap(),
            [
                Err(invalid),
                Err(invalid),
                Ok(HostReply::Path(Some(PathBuf::from("/tmp/a.layout")))),
            ]
        );
    }
}

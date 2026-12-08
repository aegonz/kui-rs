//! What a host job does (host-seam note §4): the system services the
//! process executor and the worker run. Off macOS every request answers
//! `Unsupported`.
//!
//! Every service makes the request's own check first
//! ([`HostRequest::check`]), as the fake host does, so the two refuse
//! alike.

#[cfg(target_os = "macos")]
mod open_url;

use kui_types::host::{HostError, HostJob, HostReply, HostRequest};

/// Answer `job` with `result`. A request nobody waits on (`host_send`, a
/// handle's `send` keeps its own log) has its error logged here, at debug
/// level, with its ticket: no URL, which may carry a token.
pub(crate) fn answer(job: HostJob, result: Result<HostReply, HostError>) {
    let ticket = job.ticket;
    let error = result.as_ref().err().copied();
    if !job.answer(result)
        && let Some(error) = error
    {
        tracing::debug!(?ticket, %error, "a host request nobody waits on failed");
    }
}

/// The process executor's services: one main job, on the main thread. A
/// cancel that reaches it names a request already run or running, which
/// cannot be taken back (an open URL handed to LaunchServices).
pub(crate) fn run_main(job: HostJob) {
    if matches!(job.request, HostRequest::Cancel { .. }) {
        return;
    }
    if let Err(error) = job.request.check() {
        answer(job, Err(error));
        return;
    }
    #[cfg(target_os = "macos")]
    open_url::run(job);
    #[cfg(not(target_os = "macos"))]
    answer(job, Err(HostError::Unsupported));
}

/// The worker's services: none yet (the Keychain's land with its PR), so
/// every request answers `Unsupported`. A cancel that reaches the worker
/// names a request already run or running.
pub(crate) fn run_worker(job: HostJob) {
    if matches!(job.request, HostRequest::Cancel { .. }) {
        return;
    }
    answer(job, Err(HostError::Unsupported));
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use kui_types::host::{Activate, Executor, HostReply, OpenUrl, ReplySink, Reveal};

    use super::*;

    type Log = Arc<Mutex<Vec<Result<HostReply, HostError>>>>;

    struct Record(Log);

    impl ReplySink for Record {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            self.0.lock().unwrap().push(result);
        }
    }

    fn job(log: &Log, request: HostRequest) -> HostJob {
        HostJob::new(request, Some(Box::new(Record(Arc::clone(log)))))
    }

    /// A request its own check refuses is answered that error before any
    /// system call: no URL opens, no Finder window shows.
    #[test]
    fn a_refused_request_answers_its_check_and_calls_nothing() {
        let log = Log::default();
        run_main(job(&log, OpenUrl::web("javascript:alert(1)").into()));
        run_main(job(&log, OpenUrl::any("no scheme").into()));
        run_main(job(&log, Reveal::new(Vec::<String>::new()).into()));
        assert_eq!(
            *log.lock().unwrap(),
            [
                Err(HostError::Invalid("only an http or https URL opens here")),
                Err(HostError::Invalid("the URL has no scheme")),
                Err(HostError::Invalid("no file to reveal")),
            ]
        );
    }

    /// A cancel that reaches an executor answers nothing and calls
    /// nothing; the worker has no service yet.
    #[test]
    fn a_cancel_does_nothing_and_the_worker_has_no_service() {
        let log = Log::default();
        let cancel = |on| HostRequest::Cancel {
            ticket: kui_types::host::Ticket::next(),
            on,
        };
        run_main(job(&log, cancel(Executor::Main)));
        run_worker(job(&log, cancel(Executor::Worker)));
        assert_eq!(
            *log.lock().unwrap(),
            [Err(HostError::Lost), Err(HostError::Lost)],
            "a cancel carries no sink in production; a planted one drops unanswered"
        );
        log.lock().unwrap().clear();
        run_worker(job(&log, Activate.into()));
        assert_eq!(*log.lock().unwrap(), [Err(HostError::Unsupported)]);
    }
}

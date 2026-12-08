//! The Keychain seam's real-bundle check (host-seam note §4 (f), B6): a
//! store, a read, a delete and a read again in the real login keychain,
//! through the seam itself (`HostHandle` requests on the host worker), not
//! through raw calls as B3's probe did.
//!
//! The main thread waits on each request's future with nothing serving
//! its run loop, as the exit hook's `ExitCx::wait` does, so a Keychain
//! call that needed the main thread would never answer here.
//!
//! Package it with the bundle tool, signed with a stable identity for
//! prompt-free reruns (an ad hoc rebuild prompts again, B3's probe arm 2):
//!
//! ```text
//! cargo kui-bundle -p kui-host --example keychain_seam [--sign <identity>] \
//!   --open --wait -- cycle
//! ```
//!
//! Steps (the first argument): `cycle` (the default: store, read, delete,
//! read, delete), or one of `store`, `read`, `delete`, to split them across
//! two builds (the rebuild prompt check). `--service <name>` (default
//! `org.kui.proof.keychain`; `app` for the app's own, its bundle id) and
//! `--account <name>` (default `seam`). Each step is logged with its time,
//! and a step over a second likely waited on a prompt; the log is
//! `keychain_seam.log` beside the `.app` (or the executable).

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    mac::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("keychain_seam: macOS only (it asks macOS's Keychain)");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::fs::OpenOptions;
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::time::{Duration, Instant};

    use kui_host::app::host_seam::{HostHandle, ProcessExecutor};
    use kui_types::host::{DeleteSecret, HostError, ReadSecret, Secret, StoreSecret};

    /// What the store writes and the read expects.
    const SECRET: &str = "kui seam proof secret";

    /// The log file: beside the `.app`, or beside the executable outside a
    /// bundle.
    fn log_path() -> PathBuf {
        let exe = std::env::current_exe().unwrap_or_default();
        let bundle = exe
            .ancestors()
            .nth(3)
            .filter(|app| app.extension().is_some_and(|e| e == "app"));
        bundle
            .map_or_else(|| exe.parent(), std::path::Path::parent)
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("keychain_seam.log")
    }

    fn log(line: &str) {
        let text = format!("pid={} {line}", std::process::id());
        eprintln!("{text}");
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path())
        {
            let _ = writeln!(file, "{text}");
        }
    }

    /// The value after `name` in `args`, or `default`.
    fn flag(args: &[String], name: &str, default: &str) -> String {
        args.iter()
            .position(|arg| arg == name)
            .and_then(|at| args.get(at + 1))
            .map_or_else(|| default.to_owned(), Clone::clone)
    }

    /// One request's answer, timed and logged; `Err` names a failure.
    fn timed<T: std::fmt::Debug>(
        what: &str,
        answer: impl FnOnce() -> Result<T, HostError>,
        expected: impl FnOnce(&T) -> bool,
    ) -> Result<(), String> {
        let started = Instant::now();
        let answer = answer();
        let took = started.elapsed();
        let prompt = if took > Duration::from_secs(1) {
            " (over a second: it likely waited on a prompt)"
        } else {
            ""
        };
        let ok = answer.as_ref().is_ok_and(expected);
        log(&format!(
            "{what}: {answer:?}, {} ms{prompt}{}",
            took.as_millis(),
            if ok { "" } else { " UNEXPECTED" }
        ));
        if ok {
            Ok(())
        } else {
            Err(format!("{what} failed"))
        }
    }

    fn store(host: &HostHandle, service: Option<&str>, account: &str) -> Result<(), String> {
        let mut request = StoreSecret::new(account, SECRET);
        if let Some(service) = service {
            request = request.in_service(service);
        }
        timed(
            "store",
            || pollster::block_on(host.request(request)),
            |()| true,
        )
    }

    fn read(
        host: &HostHandle,
        service: Option<&str>,
        account: &str,
        present: bool,
    ) -> Result<(), String> {
        let mut request = ReadSecret::new(account);
        if let Some(service) = service {
            request = request.in_service(service);
        }
        let expected = present.then(|| Secret::from(SECRET));
        timed(
            "read",
            || pollster::block_on(host.request(request)),
            |got| *got == expected,
        )
    }

    fn delete(
        host: &HostHandle,
        service: Option<&str>,
        account: &str,
        present: bool,
    ) -> Result<(), String> {
        let mut request = DeleteSecret::new(account);
        if let Some(service) = service {
            request = request.in_service(service);
        }
        timed(
            "delete",
            || pollster::block_on(host.request(request)),
            |found| *found == present,
        )
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let step = args
            .first()
            .filter(|arg| !arg.starts_with("--"))
            .map_or("cycle", String::as_str);
        let service = flag(&args, "--service", "org.kui.proof.keychain");
        let service = (service != "app").then_some(service.as_str());
        let account = flag(&args, "--account", "seam");
        log(&format!(
            "--- start: step {step}, service {}, account {account}",
            service.unwrap_or("(the app's own)")
        ));
        let executor = ProcessExecutor::system();
        let host = executor.handle();
        let result = match step {
            "store" => store(&host, service, &account),
            "read" => read(&host, service, &account, true),
            "delete" => delete(&host, service, &account, true),
            "cycle" => store(&host, service, &account)
                .and_then(|()| read(&host, service, &account, true))
                .and_then(|()| delete(&host, service, &account, true))
                .and_then(|()| read(&host, service, &account, false))
                .and_then(|()| delete(&host, service, &account, false)),
            other => Err(format!("unknown step `{other}`: cycle|store|read|delete")),
        };
        let stopped = executor.stop(Duration::from_secs(1));
        match result {
            Ok(()) => {
                log(&format!("--- end: ok (worker stopped: {stopped})"));
                ExitCode::SUCCESS
            }
            Err(why) => {
                log(&format!("--- end: {why} (worker stopped: {stopped})"));
                ExitCode::FAILURE
            }
        }
    }
}

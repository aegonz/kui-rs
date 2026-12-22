//! A child process's output, read without a pipe.

// Files, not pipes. macOS has no `pipe2`: std makes a pipe, then marks its
// ends close-on-exec (`sys/pipe/unix.rs`: `cvt(libc::pipe(..))?`, then
// `fd1.set_cloexec()?`). A child that another thread starts in between
// inherits the writing end, and a read to the pipe's end waits for that
// child too. A file has no such end.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read as _};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Runs `command` to its end and returns its output.
///
/// As [`Command::output`], but it waits for the command alone: a process
/// the command started that still holds the output open is not waited for,
/// nor is any other child of this process. Use it where another thread may
/// start a child that lives long.
///
/// The command reads no input. Its stdin, stdout and stderr settings are
/// replaced for good. Give the program as a path if the command sets
/// `PATH`, and use no `pre_exec`: otherwise std forks, and waits on a pipe
/// of its own.
///
/// # Errors
///
/// When the command does not start, or a file for its output cannot be made
/// in the temp directory or read back. A full disk may give no error: the
/// command's own writes fail, and its output is short.
pub fn output(command: &mut Command) -> io::Result<Output> {
    let (stdout, said) = unnamed_file()?;
    let (stderr, complained) = unnamed_file()?;
    let status = command
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .status()?;
    Ok(Output {
        status,
        stdout: read(said)?,
        stderr: read(complained)?,
    })
}

/// A new file in the temp directory, open twice: for the child to write,
/// and for this process to read, each with an offset of its own. Its name
/// is removed at once, so a process killed later leaves nothing behind.
fn unnamed_file() -> io::Result<(File, File)> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    loop {
        let path = std::env::temp_dir().join(format!(
            "kui-test-support-output-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(written) => {
                let read = File::open(&path);
                std::fs::remove_file(&path)?;
                return Ok((written, read?));
            }
            // Left by a process of this pid that was killed before the
            // removal.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// All of `file`.
fn read(mut file: File) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::MetadataExt as _;
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_output_reads_back() {
        let read = output(Command::new("sh").args(["-c", "echo said; echo wrong >&2; exit 3"]))
            .expect("sh runs");
        assert_eq!(read.stdout, b"said\n");
        assert_eq!(read.stderr, b"wrong\n");
        assert_eq!(read.status.code(), Some(3));
    }

    #[test]
    fn a_file_for_the_output_has_no_name() {
        let (_written, read) = unnamed_file().expect("a file");
        assert_eq!(read.metadata().expect("its metadata").nlink(), 0);
    }

    /// The output is there while a process that holds it open still runs,
    /// as a child that inherited a pipe's writing end would. That process
    /// ends when the test lets it go, not after a time: the test itself may
    /// be stopped for minutes.
    #[test]
    fn a_process_that_holds_the_output_open_is_not_waited_for() {
        const HOLDER: &str = "while kill -0 $PPID && [ ! -e \"$0\" ]; do sleep 1; done \
                              2>/dev/null & echo said";
        let let_go =
            std::env::temp_dir().join(format!("kui-test-support-let-go-{}", std::process::id()));
        let _ = std::fs::remove_file(&let_go);
        let (say, said) = channel();
        let reader = std::thread::spawn({
            let let_go = let_go.clone();
            move || {
                let read = output(Command::new("sh").args(["-c", HOLDER]).arg(let_go));
                let _ = say.send(());
                read
            }
        });
        // Counted in polls, not the wall clock: a minute awake, at least.
        let arrived = (0..6_000).any(|_| {
            said.recv_timeout(Duration::from_millis(10)) != Err(RecvTimeoutError::Timeout)
        });
        std::fs::write(&let_go, "").expect("let the holder go");
        let read = reader.join().expect("the reader").expect("sh runs");
        // The holder looks once a second.
        std::thread::sleep(Duration::from_millis(1_500));
        let _ = std::fs::remove_file(&let_go);
        assert_eq!(read.stdout, b"said\n");
        assert!(
            arrived,
            "the output came only once the process that held it open had ended"
        );
    }
}

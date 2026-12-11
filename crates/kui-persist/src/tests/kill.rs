//! A real `SIGKILL` at random moments of a save loop never leaves a file
//! that does not load.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{TempDir, manual};
use crate::envelope::{self, Decoded};
use crate::shim::{self, Faults};
use crate::write::Paths;
use crate::{Opened, Persisted, Store, load};

/// The child's environment variable: the folder it saves in.
const CHILD: &str = "KUI_PERSIST_KILL_CHILD";

/// A value whose every part says which save wrote it, about 30 KB as a
/// file, so a torn file would show.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Snap {
    n: u64,
    fill: Vec<u64>,
}

impl Persisted for Snap {
    const NAME: &'static str = "snap";
    const VERSION: u32 = 1;
}

impl Snap {
    fn new(n: u64) -> Self {
        Self {
            n,
            fill: vec![n; 4096],
        }
    }

    fn whole(&self) -> bool {
        self.fill.len() == 4096 && self.fill.iter().all(|&v| v == self.n)
    }
}

/// The child: saves `Snap::new(1)`, `Snap::new(2)`, ... in a loop, on the
/// calling thread, with the syncs skipped (a kill does not lose the page
/// cache, so the syncs prove nothing here and only slow the loop). Says
/// "ready" after its first save. Does nothing outside the kill test.
#[test]
fn kill9_child() {
    let Ok(dir) = std::env::var(CHILD) else {
        return;
    };
    let faults = Faults::new(dir.as_ref());
    faults.no_sync();
    let (store, _) = Store::<Snap>::open(dir.as_ref(), manual()).expect("open");
    for n in 1.. {
        store.set(Snap::new(n));
        store.save_now().expect("save");
        if n == 1 {
            println!("ready");
        }
    }
}

/// A small generator for the kill times; its seed is printed on failure.
struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// 1,000 times: a child saves in a loop and is killed with `SIGKILL` at a
/// random moment; the file then loads, as one whole snapshot, and so does
/// its `.bak`.
#[test]
fn kill9_never_tears() {
    let _spawns = super::spawns();
    let dir = TempDir::new("kill9");
    let folder = shim::canonical(dir.path());
    let paths = Paths::new(&folder, Snap::NAME);
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64 | 1);
    let mut random = Xorshift(seed);
    let exe = std::env::current_exe().expect("the test binary");
    let start = Instant::now();
    let mut newest = 0;
    for round in 0..1000 {
        let mut child = Command::new(&exe)
            .args([
                "--exact",
                "tests::kill::kill9_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, &folder)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the child");
        let mut out = BufReader::new(child.stdout.take().expect("the child's output"));
        let mut line = String::new();
        loop {
            line.clear();
            let read = out.read_line(&mut line).expect("read the child");
            assert!(
                read > 0,
                "the child ended before its first save (seed {seed})"
            );
            // The test harness may print the test's name on the same line.
            if line.trim_end().ends_with("ready") {
                break;
            }
        }
        thread::sleep(Duration::from_micros(random.next() % 4000));
        child.kill().expect("kill the child");
        child.wait().expect("reap the child");

        let loaded = load::load::<Snap>(&paths, false)
            .unwrap_or_else(|e| panic!("round {round} (seed {seed}): {e}"));
        assert_eq!(
            loaded.opened,
            Opened::Loaded,
            "round {round} (seed {seed}): the file did not load"
        );
        assert!(
            loaded.value.whole(),
            "round {round} (seed {seed}): a torn value"
        );
        assert!(loaded.value.n >= 1);
        newest = newest.max(loaded.value.n);
        // Killed before its second save, the first child leaves no `.bak`.
        if let Some(bak) = crate::fs::read(&paths.bak).expect("read the .bak") {
            match envelope::decode::<Snap>(&bak, Snap::NAME, Snap::VERSION) {
                Ok(Decoded::Current(snap)) => {
                    assert!(snap.whole(), "round {round} (seed {seed}): a torn .bak");
                }
                _ => panic!("round {round} (seed {seed}): the .bak did not load"),
            }
        }
    }
    assert!(newest > 1, "the children never got past their first save");
    eprintln!(
        "kill9_never_tears: 1000 kills in {:?}, newest snapshot {newest}",
        start.elapsed()
    );
}

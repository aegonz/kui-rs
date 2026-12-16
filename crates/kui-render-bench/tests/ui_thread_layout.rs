//! Layout at kui-core's nesting cap on a window's UI thread (F-169).
//!
//! kui-core lays out on the calling thread's stack, one nested run a
//! level, up to its cap of 1,024 levels. Layout runs on the window's UI
//! thread, which kui-host spawns with [`UI_THREAD_STACK`]. Here a chain at
//! the cap lays out on such a thread, and a chain one past it panics there
//! naming the cap, where a thread with Rust's default 2 MB stack would
//! overflow first in a dev build.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeKind};
use kui_core::phase::{Body, Config, MeasureCx, Phases, Rd, lane};
use kui_core::slots::At;
use kui_host::app::ui_thread::{UI_THREAD_STACK, UiThread, UiThreadExit};
use kui_host::app::wake::WakeSlot;
use kui_records::{DeltaCapacity, FrameDelta};

/// kui-core's nesting cap (`MAX_NESTING`, private to that crate).
const CAP: usize = 1024;

/// A link of the chain: the default body, the stack rule.
struct Link;

impl Body for Link {}

/// The chain's end: a fixed size.
struct Leaf;

impl Body for Leaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(10.0, 10.0)
    }
}

/// Lay out a chain of `nodes` nodes from a root, each the only child of
/// the one before, so its runs nest `nodes` levels deep. Returns the
/// chain's end's rect.
fn lay_out_chain(nodes: usize) -> [f32; 4] {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: 64,
        runs: 64,
        edits: 64,
        ids: 64,
    });
    let spec = MountSpec::new(NodeKind::new(1));
    let mut lease = phases.lease();
    let mut parent = None;
    for _ in 1..nodes {
        parent = Some(lease.mount(parent, At::End, spec, Link).expect("a mount"));
    }
    let leaf = lease.mount(parent, At::End, spec, Leaf).expect("a mount");
    phases.frame(false, &mut delta);
    phases.rect(leaf).expect("a mounted node")
}

/// `rx`'s value, waiting up to a minute of this loop's own running (each
/// gap between its polls counted up to 100 ms, so a stop of the test run
/// counts as one gap); `None` if the sender is gone or the minute ran out.
fn counted_recv<T>(rx: &mpsc::Receiver<T>) -> Option<T> {
    let (mut last, mut ran) = (Instant::now(), Duration::ZERO);
    loop {
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(value) => return Some(value),
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        ran += now
            .saturating_duration_since(last)
            .min(Duration::from_millis(100));
        last = now;
        if ran >= Duration::from_mins(1) {
            return None;
        }
    }
}

/// Run `body` on a UI thread as kui-host spawns one, and join it: after
/// its value came ([`counted_recv`]), so the join waits only for a thread
/// that has nothing left to run.
fn on_a_ui_thread<T: Send + 'static>(
    name: &str,
    body: impl FnOnce() -> T + Send + 'static,
) -> (UiThreadExit, Option<T>) {
    let (tx, rx) = mpsc::channel();
    let thread = UiThread {
        name: name.to_owned(),
        on_exit: None,
        on_death: None,
    };
    let handle = thread
        .spawn_with(WakeSlot::new(), move || {
            let _ = tx.send(body());
        })
        .expect("a UI thread");
    let value = counted_recv(&rx);
    let exit = handle.join_within(Duration::from_secs(30));
    (exit, value)
}

/// A chain at the cap lays out on the UI thread, down to its end.
#[test]
fn a_ui_thread_lays_out_a_chain_at_the_nesting_cap() {
    assert_eq!(UI_THREAD_STACK, 8 << 20);
    let (exit, leaf) = on_a_ui_thread("kui-ui-cap-test", || lay_out_chain(CAP));
    assert_eq!(exit, UiThreadExit::Returned);
    assert_eq!(leaf, Some([0.0, 0.0, 10.0, 10.0]));
}

/// One level past the cap panics on the UI thread, naming the cap: the
/// stack holds the cap's runs and the panic, so the layout unwinds and
/// does not overflow.
#[test]
fn a_ui_thread_panics_one_level_past_the_nesting_cap() {
    let (exit, message) = on_a_ui_thread("kui-ui-past-cap-test", || {
        let outcome = std::panic::catch_unwind(|| lay_out_chain(CAP + 1));
        let payload = outcome.expect_err("a panic");
        payload
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default()
    });
    assert_eq!(exit, UiThreadExit::Returned);
    let message = message.expect("the layout's panic message");
    assert!(message.contains("past the cap of 1024 levels"), "{message}");
}

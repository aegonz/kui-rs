//! B1 (k-design R1, R8): no frame-path thread polls a kui-tokio future.
//! Each future kui-tokio hands out asserts in debug that its thread is not
//! a frame-path thread (`FramePath`), so polling one on a thread marked
//! `Ui` or `Render` panics; the control polls the same futures on an
//! unmarked thread, as a runtime's worker is, and they pass.

#![cfg(debug_assertions)]

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::{Context, Waker};
use std::time::Duration;

use kui_core::cells::Changes;
use kui_core::inbox::{Inbox, Never};
use kui_tokio::{Cancel, Scope, Sender, Serve, outbox};
use kui_types::FramePath;

/// One kui-tokio future, polled once.
type Poll = fn(&tokio::runtime::Handle);

fn poll_once<F: Future>(future: F) {
    let _ = pin!(future).poll(&mut Context::from_waker(Waker::noop()));
}

/// Every future kui-tokio hands out, each polled once.
const FUTURES: &[(&str, Poll)] = &[
    ("Sender::send", |_| {
        let changes = Changes::new(8, || {});
        let (_inbox, tx) = Inbox::<u32>::new(&changes, 1, Never);
        poll_once(Sender::new(tx).send(1));
    }),
    ("Sender::send_with", |_| {
        let changes = Changes::new(8, || {});
        let (_inbox, tx) = Inbox::<u32>::new(&changes, 1, Never);
        poll_once(Sender::new(tx).send_with(|event| *event = 1));
    }),
    ("Sender::ready", |_| {
        let changes = Changes::new(8, || {});
        let (_inbox, tx) = Inbox::<u32>::new(&changes, 1, Never);
        poll_once(Sender::new(tx).ready());
    }),
    ("QueueRx::recv", |_| {
        let (_tx, mut rx) = outbox::queue::<u32>(2);
        poll_once(rx.recv());
    }),
    ("QueueRx::recv_with", |_| {
        let (_tx, mut rx) = outbox::queue::<u32>(2);
        poll_once(rx.recv_with(|item| *item));
    }),
    ("QueueRx::drain_paused", |_| {
        let (_tx, mut rx) = outbox::queue::<u32>(2);
        rx.pause();
        poll_once(rx.drain_paused(drop));
    }),
    ("NewestRx::changed", |_| {
        let (_tx, mut rx) = outbox::newest::<u32>(0);
        poll_once(rx.changed());
    }),
    ("Cancel::cancelled", |handle| {
        let mut scope = Scope::new(handle);
        let (cancel_tx, cancel_rx) = std::sync::mpsc::channel();
        scope
            .spawn(move |cancel| {
                let _ = cancel_tx.send(cancel);
                async {}
            })
            .expect("an open scope");
        let cancel = cancel_rx.recv().expect("the task's cancel");
        poll_once(cancel.cancelled());
    }),
    ("Scope::close", |handle| {
        let scope = Scope::new(handle);
        poll_once(scope.close(Duration::ZERO));
    }),
    ("Server::serve", |handle| {
        let changes = Changes::new(8, || {});
        let (_call, _replies, server) = kui_tokio::call::<u32, u32, ()>(&changes);
        poll_once(server.serve(a_cancel(handle), Serve::default(), |n| async move { Ok(n) }));
    }),
];

/// A scope's `Cancel`, from a task it spawned.
fn a_cancel(handle: &tokio::runtime::Handle) -> Cancel {
    let mut scope = Scope::new(handle);
    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel();
    scope
        .spawn(move |cancel| {
            let _ = cancel_tx.send(cancel);
            async {}
        })
        .expect("an open scope");
    cancel_rx.recv().expect("the task's cancel")
}

/// Poll each future on a thread marked `path` (or none), and report each
/// one's panic message.
fn polled_on(path: Option<FramePath>) -> Vec<(&'static str, Option<String>)> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let handle = runtime.handle().clone();
    std::thread::spawn(move || {
        // The runtime's context, which `Scope::close`'s timer needs, as a
        // worker has it; the mark is the only difference.
        let _context = handle.enter();
        let _path = path.map(FramePath::enter);
        FUTURES
            .iter()
            .map(|(name, poll)| {
                let panicked = catch_unwind(AssertUnwindSafe(|| poll(&handle))).err();
                let message = panicked.map(|payload| {
                    payload
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                        .unwrap_or_default()
                });
                (*name, message)
            })
            .collect()
    })
    .join()
    .expect("the polling thread")
}

#[test]
fn every_future_refuses_a_frame_path_thread() {
    for path in [FramePath::Ui, FramePath::Render] {
        for (name, panicked) in polled_on(Some(path)) {
            let message = panicked.unwrap_or_else(|| panic!("{name} polled on {path:?}"));
            assert!(
                message.contains("polled on a frame-path thread"),
                "{name} on {path:?}: {message}"
            );
        }
    }
}

#[test]
fn control_every_future_polls_on_an_unmarked_thread() {
    for (name, panicked) in polled_on(None) {
        assert_eq!(panicked, None, "{name} panicked on an unmarked thread");
    }
}

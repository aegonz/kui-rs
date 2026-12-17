//! The background watch (`kui_host::app::background`) sees the app resign
//! active and hide, and nothing else, until it drops; the active watch
//! sees it about to resign and having become active, and nothing else,
//! until it drops.
//!
//! AppKit's notifications are posted on the process's default center from
//! the test's thread, with no object and with one (AppKit posts them with
//! the application): the watch's function is `Send + Sync`, and with no
//! queue it runs inside the post. The tests are a file of their own, so no
//! other test's observer in this process sees their posts, nor they
//! theirs; they take turns ([`SERIAL`]), each counting only its own.

#![cfg(target_os = "macos")]

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kui_host::app::background::{ActiveWatch, Background, BackgroundWatch};
use objc2_06::runtime::NSObject;
use objc2_app_kit_03::{
    NSApplicationDidBecomeActiveNotification, NSApplicationDidHideNotification,
    NSApplicationDidResignActiveNotification, NSApplicationDidUnhideNotification,
    NSApplicationWillBecomeActiveNotification, NSApplicationWillResignActiveNotification,
    NSWindowDidResignKeyNotification,
};
use objc2_foundation_03::{NSNotificationCenter, NSNotificationName};

/// The tests' turns: each posts to the whole process.
static SERIAL: Mutex<()> = Mutex::new(());

/// This test's turn, though an earlier one failed.
fn turn() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Posts `name` with no object.
fn post(name: &NSNotificationName) {
    // SAFETY: a name AppKit posts, with no object.
    unsafe { NSNotificationCenter::defaultCenter().postNotificationName_object(name, None) };
}

/// Posts `name` with an object, as AppKit posts its own with the
/// application.
fn post_from_sender(name: &NSNotificationName) {
    let sender = NSObject::new();
    // SAFETY: a name AppKit posts, with a live object.
    unsafe {
        NSNotificationCenter::defaultCenter().postNotificationName_object(name, Some(&sender));
    }
}

/// AppKit's resign-active and hide names.
fn background_names() -> (&'static NSNotificationName, &'static NSNotificationName) {
    // SAFETY: AppKit's notification names are immutable statics.
    unsafe {
        (
            NSApplicationDidResignActiveNotification,
            NSApplicationDidHideNotification,
        )
    }
}

#[test]
fn the_watch_sees_the_app_resign_active_and_hide_until_it_drops() {
    let _turn = turn();
    let (resign, hide) = background_names();
    // SAFETY: AppKit's notification names are immutable statics.
    let not_background: [&NSNotificationName; 3] = unsafe {
        [
            NSApplicationDidBecomeActiveNotification,
            NSApplicationDidUnhideNotification,
            NSWindowDidResignKeyNotification,
        ]
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&seen);
    let watch = BackgroundWatch::install(move |background| {
        into.lock().expect("the list").push(background);
    })
    .expect("a watch on macOS");
    let seen_now = || seen.lock().expect("the list").clone();

    post(resign);
    post(hide);
    assert_eq!(
        seen_now(),
        [Background::Deactivated, Background::Hidden],
        "resigning active and hiding are each seen once, in order"
    );
    // With a sender, as AppKit posts them.
    post_from_sender(resign);
    post_from_sender(hide);
    let both_twice = [
        Background::Deactivated,
        Background::Hidden,
        Background::Deactivated,
        Background::Hidden,
    ];
    assert_eq!(
        seen_now(),
        both_twice,
        "a post with a sender did not reach the watch"
    );

    // Coming back, and a window losing the keyboard while the app stays
    // active (a sheet, a panel, another of its windows), are not the
    // background.
    for name in not_background {
        post(name);
        post_from_sender(name);
    }
    assert_eq!(
        seen_now(),
        both_twice,
        "activating, unhiding or a window resigning key went to the watch"
    );

    drop(watch);
    post(resign);
    post(hide);
    assert_eq!(
        seen_now(),
        both_twice,
        "a dropped watch still saw the app go to the background"
    );
}

/// A panic in the watch's function stays inside it: the post returns, and
/// the watch goes on seeing the app go to the background.
#[test]
fn a_panic_in_the_function_stays_inside_the_post() {
    let _turn = turn();
    let (resign, hide) = background_names();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&seen);
    let watch = BackgroundWatch::install(move |background| {
        into.lock().expect("the list").push(background);
        assert_ne!(
            background,
            Background::Deactivated,
            "the function panics on resigning active (expected)"
        );
    })
    .expect("a watch on macOS");

    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        post(resign);
        post(hide);
    }));
    assert!(
        caught.is_ok(),
        "the function's panic unwound out of the post"
    );
    assert_eq!(
        *seen.lock().expect("the list"),
        [Background::Deactivated, Background::Hidden],
        "the watch stopped after its function panicked"
    );
    drop(watch);
}

/// The active watch: `false` as the app is about to resign active (before
/// its key window resigns key), `true` once it became active, with or
/// without a sender; nothing for the resign done, a hide, an unhide, the
/// activation to come or a window resigning key; nothing once dropped.
#[test]
fn the_active_watch_sees_the_app_resign_and_become_active_until_it_drops() {
    let _turn = turn();
    let (did_resign, hide) = background_names();
    // SAFETY: AppKit's notification names are immutable statics.
    let (resign, become_active, not_activity): (_, _, [&NSNotificationName; 5]) = unsafe {
        (
            NSApplicationWillResignActiveNotification,
            NSApplicationDidBecomeActiveNotification,
            [
                did_resign,
                hide,
                NSApplicationDidUnhideNotification,
                NSApplicationWillBecomeActiveNotification,
                NSWindowDidResignKeyNotification,
            ],
        )
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&seen);
    let watch = ActiveWatch::install(move |active| {
        into.lock().expect("the list").push(active);
    })
    .expect("a watch on macOS");
    let seen_now = || seen.lock().expect("the list").clone();

    post(resign);
    post(become_active);
    post_from_sender(resign);
    post_from_sender(become_active);
    let four = [false, true, false, true];
    assert_eq!(
        seen_now(),
        four,
        "each resign and activation seen once, in order"
    );
    for name in not_activity {
        post(name);
        post_from_sender(name);
    }
    assert_eq!(
        seen_now(),
        four,
        "the resign done, a hide, an unhide, the activation to come or a window resigning key \
         went to the active watch"
    );
    drop(watch);
    post(resign);
    post(become_active);
    assert_eq!(
        seen_now(),
        four,
        "a dropped watch still saw the app's state"
    );
}

//! F-497: making a queue outbox turns on the host loop's held wakes for the
//! process (`kui_types::wake_defer::enable`). A process with no kui-tokio
//! outbox keeps them off, so its loop opens no scope. Its own test binary,
//! one test: the flag is process-wide and sticky, and nothing else here may
//! make an outbox first. (A newest slot's `enable` is covered by the login
//! test: a call's request slot is one.)

use kui_tokio::outbox;
use kui_types::wake_defer;

#[test]
fn making_a_queue_turns_the_held_wakes_on() {
    assert!(!wake_defer::enabled(), "off before any outbox");
    let (_tx, _rx) = outbox::queue::<u64>(8);
    assert!(wake_defer::enabled(), "on once a queue is made");
}

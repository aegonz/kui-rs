//! The host stamps input with the OS event time. Outside its test module,
//! `event_loop.rs` calls the event clock in the eight input handlers and
//! keeps the receive time only where AppKit delivers no input event (focus,
//! file drop), each marked on the line above.

const EVENT_LOOP: &str = include_str!("../src/app/event_loop.rs");
const RECEIVE_TIME_MARKER: &str = "// Receive time:";

fn production() -> &'static str {
    let end = EVENT_LOOP
        .find("#[cfg(test)]\nmod tests {")
        .expect("event_loop.rs has a test module");
    &EVENT_LOOP[..end]
}

#[test]
fn every_input_handler_stamps_through_the_event_clock() {
    let source = production();
    assert_eq!(
        source
            .matches("self.event_clock.stamp(OsInputKind::")
            .count(),
        8
    );
    for kind in [
        "Pointer", "Button", "Wheel", "Magnify", "Entered", "Exited", "Key", "Ime",
    ] {
        assert!(
            source.contains(&format!("self.event_clock.stamp(OsInputKind::{kind})")),
            "{kind} is stamped"
        );
    }
}

#[test]
fn the_receive_time_is_kept_only_where_marked() {
    let source = production();
    let receive = source.matches("EventTimestamp::now()").count();
    assert_eq!(
        receive, 3,
        "focus gained or lost, the pointer entering on focus, a file drop"
    );
    assert_eq!(source.matches(RECEIVE_TIME_MARKER).count(), receive);
    let lines: Vec<&str> = source.lines().collect();
    for (at, line) in lines.iter().enumerate() {
        if line.contains("EventTimestamp::now()") {
            let above = at
                .checked_sub(1)
                .map_or("", |above| lines[above].trim_start());
            assert!(
                above.starts_with(RECEIVE_TIME_MARKER),
                "event_loop.rs:{} keeps the receive time without the marker above it",
                at + 1
            );
        }
    }
}

//! The host stamps input with the OS event time. Outside its test module,
//! `event_loop.rs` calls the event clock in the eight input handlers, each
//! with the kind of its own winit event, and keeps the receive time only
//! where AppKit delivers no input event (focus, file drop), each marked on
//! the line above.

const EVENT_LOOP: &str = include_str!("../src/app/event_loop.rs");
const RECEIVE_TIME_MARKER: &str = "// Receive time:";

/// Each input handler and the one kind it stamps as. The kind decides
/// which `NSEvent` types may back the stamp, so a kind in the wrong handler
/// sends that handler's events to the receive time.
const HANDLER_KINDS: [(&str, &str); 8] = [
    ("handle_cursor_moved", "Pointer"),
    ("handle_mouse_input", "Button"),
    ("handle_mouse_wheel", "Wheel"),
    ("handle_pinch_gesture", "Magnify"),
    ("handle_cursor_entered", "Entered"),
    ("handle_cursor_left", "Exited"),
    ("handle_keyboard_input", "Key"),
    ("handle_ime", "Ime"),
];

fn production() -> &'static str {
    let end = EVENT_LOOP
        .find("#[cfg(test)]\nmod tests {")
        .expect("event_loop.rs has a test module");
    &EVENT_LOOP[..end]
}

/// The source of method `name`, up to the next method of its impl.
fn method(source: &'static str, name: &str) -> &'static str {
    let signature = format!("\n    fn {name}(");
    assert_eq!(source.matches(&signature).count(), 1, "one `fn {name}`");
    let start = source.find(&signature).expect("counted above") + 1;
    let end = source[start..]
        .find("\n    fn ")
        .map_or(source.len(), |len| start + len);
    &source[start..end]
}

#[test]
fn every_input_handler_stamps_through_the_event_clock() {
    let source = production();
    assert_eq!(
        source
            .matches("self.event_clock.stamp(OsInputKind::")
            .count(),
        HANDLER_KINDS.len(),
        "the input handlers stamp, and nothing else does"
    );
    for (handler, kind) in HANDLER_KINDS {
        let body = method(source, handler);
        assert!(
            body.contains(&format!("self.event_clock.stamp(OsInputKind::{kind})")),
            "{handler} stamps as {kind}"
        );
        assert_eq!(
            body.matches("OsInputKind::").count(),
            1,
            "{handler} names no other kind"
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

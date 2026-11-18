//! Where the host makes the calls a window's UI thread wrote. winit's event
//! loop cannot run in a test, so this reads `event_loop.rs`: outside its
//! test module, the host makes them in three places, each checked here.
//!
//! - `new_events`, at the start of every run-loop turn, for every window
//!   that owes calls: the calls are made before any event of a later turn
//!   than their write is handled.
//! - `window_event`, before the event is forwarded, for that window.
//! - `user_event`, on the window's own wake, which may come late.

const EVENT_LOOP: &str = include_str!("../src/app/event_loop.rs");

fn production() -> &'static str {
    let end = EVENT_LOOP
        .find("#[cfg(test)]\nmod tests {")
        .expect("event_loop.rs has a test module");
    &EVENT_LOOP[..end]
}

/// The source of method `name`, up to the next method of its impl.
fn method(name: &str) -> &'static str {
    let source = production();
    let signature = format!("\n    fn {name}(");
    assert_eq!(source.matches(&signature).count(), 1, "one `fn {name}`");
    let start = source.find(&signature).expect("counted above") + 1;
    let end = source[start..]
        .find("\n    fn ")
        .map_or(source.len(), |len| start + len);
    &source[start..end]
}

#[test]
fn every_turn_starts_by_making_every_window_s_owed_calls() {
    let body = method("new_events");
    assert!(
        body.contains("self.drain_host_calls();"),
        "new_events drains every window's cell:\n{body}"
    );
    let drain = method("drain_host_calls");
    assert!(
        drain.contains(".entries()") && drain.contains("make_owed_host_calls("),
        "the drain visits every window:\n{drain}"
    );
}

#[test]
fn a_window_event_is_handled_after_its_window_s_owed_calls() {
    let body = method("window_event");
    let drain = body
        .find("make_owed_host_calls(")
        .expect("window_event drains its window's cell");
    let forward = body.find("match event {").expect("window_event dispatches");
    assert!(drain < forward, "the drain comes before the event:\n{body}");
}

#[test]
fn a_window_s_wake_makes_its_calls() {
    let body = method("user_event");
    assert!(
        body.contains("HostWake::HostCalls(id) => self.apply_host_calls(id),"),
        "{body}"
    );
    let apply = method("apply_host_calls");
    assert!(apply.contains("entry.host_calls.take()"), "{apply}");
}

//! What tests share across crates (the `testing` feature): a hold on every
//! log line's interest for tests that capture tracing events.

use std::sync::OnceLock;

use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Dispatch, Event, Metadata, Subscriber};

/// Make a capture see each line its thread reaches, whichever thread
/// reached the line first (F-866, F-1094).
///
/// A test that captures events through a scoped subscriber
/// (`tracing::subscriber::with_default`) calls this before it registers
/// the subscriber, and so does a test that reaches a line a capturing test
/// also reaches. kui-widgets' icon test keeps a copy, as kui-widgets may
/// not depend on kui-host.
///
/// tracing works out once, when a thread first reaches a log line, whether
/// any subscriber wants it, and keeps the answer for every thread. In
/// tracing-core 0.1.36, while at most one dispatcher is registered (a lone
/// capture), `Dispatchers::register_dispatch` sets `has_just_one`, and a
/// line first reached then asks only the reaching thread's own default
/// (`Rebuilder::JustOne`), and takes no lock. So a line another test
/// reaches first, with nothing capturing on its thread, is kept as "never"
/// after a capture here worked every line out afresh, and the capture
/// misses it.
///
/// Two subscribers that take nothing are registered for good, so the
/// count of registered dispatchers never falls to one. tracing then asks
/// every registered dispatcher, under the lock it registers a dispatcher
/// under: a capture already registered is asked, and one registered later
/// works every line out again after. Neither raises the level filter
/// (their hint is off): while no capture is registered, every line stops
/// at the level check and nothing is kept for it. What is left is a test
/// that does not call this, first reaching a shared line before any test
/// has, and stalled through another test's whole capture set up: far
/// rarer.
pub fn hold_interest() {
    static HELD: OnceLock<[Dispatch; 2]> = OnceLock::new();
    HELD.get_or_init(|| [Dispatch::new(Deaf), Dispatch::new(Deaf)]);
}

/// A subscriber that takes nothing and raises no level ([`hold_interest`]).
struct Deaf;

impl Subscriber for Deaf {
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        Interest::never()
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::OFF)
    }

    fn enabled(&self, _: &Metadata<'_>) -> bool {
        false
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, _: &Event<'_>) {}

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

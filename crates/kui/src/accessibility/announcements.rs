//! Live-region announcements bridged to platform assistive technologies.
//!
//! Announcements are transient, screen-reader-spoken messages that don't
//! belong to a persistent UI element — for example, a "Saved" toast or a
//! validation error. They map to AccessKit's `Live` property under the hood.
//!
//! # Architecture
//!
//! - [`Announcer`] — a cheaply-cloneable producer handle. Components call
//!   [`Announcer::polite`] or [`Announcer::assertive`] to queue a message.
//! - [`AnnouncerSink`] — the consumer side, owned by the AT pump (typically
//!   the [`crate::view_host::container::ViewContainer`] when it builds an
//!   accessibility tree update). Drains pending announcements and emits a
//!   virtual live-region node into the tree.
//! - [`AnnouncementPriority`] — `Polite` (waits for the screen reader to be
//!   idle) or `Assertive` (interrupts).
//!
//! Use [`Announcer::pair`] to construct a producer/consumer pair. The
//! announcer is then injected into [`crate::component::ComponentServices`]
//! so any component can fire announcements without taking a direct
//! dependency on the AT layer.

use std::sync::Arc;

use parking_lot::Mutex;

/// Priority hint for a live-region announcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AnnouncementPriority {
    /// Wait for the screen reader to be idle before speaking. Default.
    #[default]
    Polite,
    /// Interrupt the current utterance and speak immediately.
    Assertive,
}

impl AnnouncementPriority {
    /// Convert to the corresponding AccessKit `Live` value.
    #[inline]
    #[must_use]
    pub const fn to_accesskit(self) -> accesskit::Live {
        match self {
            Self::Polite => accesskit::Live::Polite,
            Self::Assertive => accesskit::Live::Assertive,
        }
    }
}

/// A queued live-region announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    /// Spoken text.
    pub text: String,
    /// Priority hint.
    pub priority: AnnouncementPriority,
}

impl Announcement {
    /// Construct an announcement.
    #[inline]
    #[must_use]
    pub fn new(text: impl Into<String>, priority: AnnouncementPriority) -> Self {
        Self {
            text: text.into(),
            priority,
        }
    }
}

#[derive(Default)]
struct AnnouncerInner {
    pending: Vec<Announcement>,
}

/// Producer handle for live-region announcements. Cheaply cloneable.
#[derive(Clone, Default)]
pub struct Announcer {
    inner: Arc<Mutex<AnnouncerInner>>,
}

impl Announcer {
    /// Create a connected producer/consumer pair.
    #[must_use]
    pub fn pair() -> (Self, AnnouncerSink) {
        let inner = Arc::new(Mutex::new(AnnouncerInner::default()));
        (
            Self {
                inner: inner.clone(),
            },
            AnnouncerSink { inner },
        )
    }

    /// Create an isolated announcer with no consumer attached. Intended for
    /// tests where the queue is inspected directly via [`Self::drain_for_testing`].
    #[must_use]
    pub fn detached() -> Self {
        Self::default()
    }

    /// Queue an announcement.
    pub fn announce(&self, text: impl Into<String>, priority: AnnouncementPriority) {
        self.inner
            .lock()
            .pending
            .push(Announcement::new(text, priority));
    }

    /// Convenience for [`AnnouncementPriority::Polite`].
    #[inline]
    pub fn polite(&self, text: impl Into<String>) {
        self.announce(text, AnnouncementPriority::Polite);
    }

    /// Convenience for [`AnnouncementPriority::Assertive`].
    #[inline]
    pub fn assertive(&self, text: impl Into<String>) {
        self.announce(text, AnnouncementPriority::Assertive);
    }

    /// Drain pending announcements directly (intended for tests).
    pub fn drain_for_testing(&self) -> Vec<Announcement> {
        std::mem::take(&mut self.inner.lock().pending)
    }
}

/// Consumer side of an [`Announcer`].
pub struct AnnouncerSink {
    inner: Arc<Mutex<AnnouncerInner>>,
}

impl AnnouncerSink {
    /// Drain all pending announcements, oldest first.
    #[must_use]
    pub fn drain(&self) -> Vec<Announcement> {
        std::mem::take(&mut self.inner.lock().pending)
    }

    /// Whether any announcements are pending without removing them.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.lock().pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_links_producer_and_consumer() {
        let (announcer, sink) = Announcer::pair();
        announcer.polite("Saved");
        announcer.assertive("Error");
        let drained = sink.drain();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].text, "Saved");
        assert_eq!(drained[0].priority, AnnouncementPriority::Polite);
        assert_eq!(drained[1].text, "Error");
        assert_eq!(drained[1].priority, AnnouncementPriority::Assertive);
        assert!(sink.is_empty());
    }

    #[test]
    fn detached_announcer_collects_via_drain_for_testing() {
        let announcer = Announcer::detached();
        announcer.polite("a");
        announcer.polite("b");
        let drained = announcer.drain_for_testing();
        assert_eq!(drained.len(), 2);
        assert!(announcer.drain_for_testing().is_empty());
    }

    #[test]
    fn priority_maps_to_accesskit_live_value() {
        assert_eq!(
            AnnouncementPriority::Polite.to_accesskit(),
            accesskit::Live::Polite
        );
        assert_eq!(
            AnnouncementPriority::Assertive.to_accesskit(),
            accesskit::Live::Assertive
        );
    }

    #[test]
    fn cloned_producer_shares_queue() {
        let (announcer, sink) = Announcer::pair();
        let other = announcer.clone();
        announcer.polite("from a");
        other.polite("from b");
        let drained = sink.drain();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].text, "from a");
        assert_eq!(drained[1].text, "from b");
    }
}

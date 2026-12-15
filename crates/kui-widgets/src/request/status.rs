//! A request's status line: one line of text, drawn in Paint, so whatever
//! happens to the request or its server nothing is laid out again.

use std::fmt;
use std::marker::PhantomData;
use std::time::Duration;

use kui_core::cells::Local;
use kui_core::layout::{Align2, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, Lens, MeasureCx, PaintCx, Rd, State, lane};
use kui_core::remote::{Failure, Reach, Remote};
use kui_core::time::FrameInstant;
use kui_text::StyleId;

use super::sources::{ReachSource, UpdatedSource};
use super::{Describe, Reason, RequestWords};
use crate::feel::Part;
use crate::kinds;
use crate::look::WidgetProps;
use crate::theme::{Token, Tone};
use crate::widget::Widget;

/// How long a server's reach must stay other than live, or than stopped,
/// before the status line says so: a reconnect that takes less is not
/// worth a word. It counts from the line's first Paint that sees the
/// reach, so a line mounted while its server has long been offline says
/// so a second after it shows.
pub(super) const HOLD: Duration = Duration::from_secs(1);
/// The bytes of text a status line reserves, and draws at most: its
/// longest line in English, with a time and a short reason, and room to
/// spare. A longer line (an app's own error or words) is cut to it.
pub(super) const GLYPHS: u32 = 96;
/// The bytes a block's reason reserves and draws at most: a long app
/// error, cut.
pub(super) const REASON_GLYPHS: u32 = 256;
/// What ends a line cut to [`GLYPHS`].
const ELLIPSIS: &str = "\u{2026}";

/// What a status line says: the first that applies, in this order: the
/// service has stopped, the server is offline, the request failed, the
/// link is reconnecting, else when the value was loaded.
#[derive(Debug, PartialEq)]
pub(super) enum Line<'a, E> {
    /// The service has stopped.
    Stopped,
    /// The server cannot be reached.
    Offline,
    /// The last request failed, or is retrying a failure.
    Failed(&'a Failure<E>),
    /// The link is opening again, or the server is silent.
    Reconnecting,
    /// All is well: when the value was loaded, if the app says.
    Updated,
}

impl<E> Clone for Line<'_, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<E> Copy for Line<'_, E> {}

impl<'a, E> Line<'a, E> {
    /// The line for `remote` with its server at `reach` (already held).
    pub(super) fn of<T>(remote: &'a Remote<T, E>, reach: Reach) -> Self {
        match reach {
            Reach::Stopped => return Self::Stopped,
            Reach::Offline => return Self::Offline,
            _ => {}
        }
        if let Some(error) = remote.error().or_else(|| remote.retrying()) {
            return Self::Failed(error);
        }
        match reach {
            Reach::Connecting | Reach::Stale => Self::Reconnecting,
            _ => Self::Updated,
        }
    }

    /// Its ink: a failure and a stopped service in the negative tone, the
    /// rest muted.
    const fn ink(&self) -> Token {
        match self {
            Self::Stopped | Self::Failed(_) => Tone::Negative.ink(),
            Self::Offline | Self::Reconnecting | Self::Updated => Token::Muted,
        }
    }
}

/// A line's words, with the time the value was loaded (`""` for none).
pub(super) struct Said<'a, E> {
    pub(super) line: Line<'a, E>,
    pub(super) updated: &'a str,
    pub(super) words: &'static RequestWords,
    pub(super) describe: Describe<E>,
}

impl<E> fmt::Display for Said<'_, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let words = self.words;
        let state = match self.line {
            Line::Stopped => words.stopped,
            Line::Offline => words.offline,
            Line::Reconnecting => words.reconnecting,
            Line::Failed(failure) => {
                let reason = Reason {
                    failure,
                    describe: self.describe,
                };
                // One full stop, though the reason ends in its own.
                write!(f, "{} ", words.could_not_refresh)?;
                let mut said = NoFinalStop {
                    f: &mut *f,
                    held: false,
                };
                fmt::write(&mut said, format_args!("{reason}"))?;
                return f.write_str(".");
            }
            Line::Updated if self.updated.is_empty() => return Ok(()),
            Line::Updated => return write!(f, "{} {}", words.updated, self.updated),
        };
        if self.updated.is_empty() {
            f.write_str(state)
        } else {
            write!(f, "{state} {} {}.", words.loaded_at, self.updated)
        }
    }
}

/// At most the given bytes of what `D` says: whole when it fits in them
/// less the ellipsis's 3 bytes, else cut at a character and ended with an
/// ellipsis. Words never draw past what their node reserved, so their
/// Paint never allocates.
pub(super) struct Capped<D>(pub(super) D, pub(super) u32);

impl<D: fmt::Display> fmt::Display for Capped<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut room = Room {
            f,
            left: self.1 as usize - ELLIPSIS.len(),
            cut: false,
        };
        let written = fmt::write(&mut room, format_args!("{}", self.0));
        // The room stopped the writes, even if the `Display` dropped the
        // error: the cut text is out, the ellipsis fits in the bytes kept
        // for it.
        if room.cut {
            return room.f.write_str(ELLIPSIS);
        }
        written
    }
}

/// Writes through to `f`, holding back one full stop at the end of what
/// it was given: the line adds its own, so a reason that ends in one is
/// not followed by a second. Only a last '.' counts: a stop followed by a
/// space, or another end mark, still gets the line's stop. Nothing is
/// buffered but that one stop.
struct NoFinalStop<'a, 'f> {
    f: &'a mut fmt::Formatter<'f>,
    held: bool,
}

impl fmt::Write for NoFinalStop<'_, '_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.is_empty() {
            return Ok(());
        }
        if std::mem::take(&mut self.held) {
            self.f.write_str(".")?;
        }
        match text.strip_suffix('.') {
            Some(head) => {
                self.held = true;
                self.f.write_str(head)
            }
            None => self.f.write_str(text),
        }
    }
}

/// The bytes left of a [`Capped`] line.
struct Room<'a, 'f> {
    f: &'a mut fmt::Formatter<'f>,
    left: usize,
    cut: bool,
}

impl fmt::Write for Room<'_, '_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() <= self.left {
            self.left -= text.len();
            return self.f.write_str(text);
        }
        let mut end = self.left;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.f.write_str(&text[..end])?;
        // Nothing more fits, even from a `Display` that drops the error.
        self.left = 0;
        self.cut = true;
        Err(fmt::Error)
    }
}

/// What a [`StatusLine`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Says {
    /// The status line: one line as tall as a key, the first line of the
    /// table that applies.
    Line,
    /// A block's reason: the failure in its words, in the presenter's
    /// style (so one line cut with an ellipsis, in the single-line style
    /// the presenter asks for), muted, at most [`REASON_GLYPHS`] bytes. Read from the remote in Measure and Paint, so a retry that
    /// keeps its failure allocates nothing and builds nothing new.
    Reason,
}

/// A request's words drawn from its cells: its status line, or a block's
/// reason ([`Says`]). The presenter mounts the line always, so a refresh
/// mounts nothing.
pub(crate) struct StatusLine<S, T, E, R, U> {
    pub(super) says: Says,
    pub(super) remote: Lens<S, Local<Remote<T, E>>>,
    pub(super) reach: R,
    pub(super) updated: U,
    pub(super) style: StyleId,
    pub(super) words: &'static RequestWords,
    pub(super) describe: Describe<E>,
}

impl<S, T, E, R: PartialEq, U: PartialEq> PartialEq for StatusLine<S, T, E, R, U> {
    fn eq(&self, other: &Self) -> bool {
        self.says == other.says
            && self.remote == other.remote
            && self.reach == other.reach
            && self.updated == other.updated
            && self.style == other.style
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && std::ptr::fn_addr_eq(self.describe, other.describe)
    }
}

impl<S, T, E, R, U> Widget for StatusLine<S, T, E, R, U>
where
    S: State,
    T: Send + 'static,
    E: Send + 'static,
    R: ReachSource,
    U: UpdatedSource,
{
    type Body = StatusBody<S, T, E, R, U>;

    fn spec(&self) -> MountSpec {
        // Only the line holds a dropped link for a second.
        let (flags, glyphs) = match self.says {
            Says::Line => (NodeFlags::WAKES, GLYPHS),
            Says::Reason => (NodeFlags::NONE, REASON_GLYPHS),
        };
        MountSpec {
            flags,
            reserve: RecordReserve::NONE.glyph_run(glyphs),
            ..MountSpec::new(kinds::REQUEST_STATUS).segment(SegmentSpec::default())
        }
    }

    fn make() -> Self::Body {
        StatusBody {
            since: None,
            widget: PhantomData,
        }
    }
}

/// [`StatusLine`]'s body: since when its server, read from which source,
/// has been other than live.
///
/// Learned in Paint, the one phase that reads the reach, which may not
/// write a cell it reads: so it is no cell, as a spinner's wait is not.
pub(crate) struct StatusBody<S, T, E, R, U> {
    since: Option<(R, FrameInstant)>,
    widget: Of<StatusLine<S, T, E, R, U>>,
}

/// A body's mark of the widget it draws, owning none of it.
type Of<W> = PhantomData<fn() -> W>;

impl<S, T, E, R, U> Body for StatusBody<S, T, E, R, U>
where
    S: State,
    T: Send + 'static,
    E: Send + 'static,
    R: ReachSource,
    U: UpdatedSource,
{
    /// The line: as tall as a key labelled in its style ([`Part::KEY`]'s
    /// room, as a [`crate::Button`] measures it), so it keeps one height
    /// whether its Retry key shows or not, and a look sets it; as wide as
    /// its flex share. It reads only the look and the style: a change of
    /// text lays nothing out. The reason: its words' size in its room.
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let props = rd.widget::<StatusLine<S, T, E, R, U>>();
        if props.says == Says::Reason {
            let remote = rd.local(rd.field(props.remote));
            let Some(failure) = remote.error().or_else(|| remote.retrying()) else {
                return cx.constraints().constrain(Size::new(0.0, 0.0));
            };
            let reason = Reason {
                failure,
                describe: props.describe,
            };
            let capped = Capped(reason, REASON_GLYPHS);
            let measured = cx.text_args(format_args!("{capped}"), props.style);
            if let Some(baseline) = measured.first_baseline {
                cx.set_baseline(baseline);
            }
            return cx.constraints().constrain(measured.size);
        }
        let layout = props.look.layout(rd, Part::KEY);
        let line = cx.text("", props.style).size.height;
        let tall = (line + layout.insets.top + layout.insets.bottom).max(layout.min.height);
        cx.constraints().constrain(Size::new(0.0, tall))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let props = rd.widget::<StatusLine<S, T, E, R, U>>();
        let remote = rd.local(rd.field(props.remote));
        if props.says == Says::Reason {
            if let Some(failure) = remote.error().or_else(|| remote.retrying()) {
                let reason = Reason {
                    failure,
                    describe: props.describe,
                };
                let ink = props.look.paint(Token::Muted);
                let capped = Capped(reason, REASON_GLYPHS);
                let at = [0.0, 0.0];
                cx.text(
                    at,
                    format_args!("{capped}"),
                    props.style,
                    Align2::LEFT_TOP,
                    ink,
                );
            }
            return;
        }
        if remote.value().is_none() {
            // The block in the content's place says it. The reach is not
            // read: a link that comes and goes paints nothing here and
            // arms no wake.
            if !cx.is_recheck() {
                self.since = None;
            }
            return;
        }
        let reach = self.held(props.reach, props.reach.reach_in_paint(rd), cx);
        let line = Line::of(remote, reach);
        let said = Said {
            line,
            // A failure's line tells no time: it reads none.
            updated: if matches!(line, Line::Failed(_)) {
                ""
            } else {
                props.updated.read_updated(rd)
            },
            words: props.words,
            describe: props.describe,
        };
        let ink = props.look.paint(line.ink());
        let at = [0.0, cx.size().height * 0.5];
        cx.text(
            at,
            format_args!("{}", Capped(said, GLYPHS)),
            props.style,
            Align2::LEFT_CENTER,
            ink,
        );
    }
}

impl<S, T, E, R: PartialEq, U> StatusBody<S, T, E, R, U> {
    /// `reach`, read from `source`, as the line tells it: live until a
    /// reach other than live or stopped has lasted [`HOLD`], with a wake at
    /// its end. A hold begun on another source starts again. A recheck
    /// changes nothing.
    fn held(&mut self, source: R, reach: Reach, cx: &mut PaintCx<'_>) -> Reach {
        let recheck = cx.is_recheck();
        if matches!(reach, Reach::Live | Reach::Stopped) {
            if !recheck {
                self.since = None;
            }
            return reach;
        }
        let now = cx.sample_time();
        let since = match &self.since {
            Some((from, since)) if *from == source => *since,
            _ => now,
        };
        if !recheck {
            self.since = Some((source, since));
        }
        if now - since < HOLD {
            cx.repaint_at(since + HOLD);
            return Reach::Live;
        }
        reach
    }
}

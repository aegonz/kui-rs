//! [`Notice`]: a strip in the page that says one thing, and [`EmptyView`]:
//! what stands where there is nothing to show.

use kui_core::layout::{
    Align2, AlignSelf, Constraints, EdgeInsets, ParentData, SelfAlign, Size, snap,
};
use kui_core::node::{MountSpec, NodeFlags};
use kui_core::phase::{Body, MeasureCx, PaintCx, Rd, lane};
use kui_text::StyleId;

use crate::button::{Button, Click};
use crate::feel::{Part, PartDraw, State, paint_part};
use crate::glyph_key::{self, GlyphKey};
use crate::icon::{Glyph, Icon, IconSize};
use crate::kinds;
use crate::label::Label;
use crate::look::{Look, WidgetProps};
use crate::segmented::BoolSource;
use crate::text::Text;
use crate::theme::{Token, Tone};
use crate::ui::{Lay, Ui};
use crate::widget::{Component, Widget};

/// The close key's name: the key shows only its glyph. In English until
/// the words of KUI's own controls can be translated, all in one place.
const CLOSE: &str = "Close";

/// The space between a notice's face and what it holds, in points. It is
/// the widget's, not its recipe's: a component's build cannot read the
/// recipe, so a theme's `NOTICE` layout names this constant.
pub const NOTICE_INSETS: EdgeInsets = EdgeInsets {
    top: 6.0,
    right: 8.0,
    bottom: 6.0,
    left: 12.0,
};
/// The space between a notice's glyph, text, action and close key.
const GAP: f32 = 8.0;

/// A bare notice's height in `style` under `look`, in points
/// ([`Notice::bare`]): the taller of an action key labelled in `style` and
/// a close key, held or not, on the device grid as a key's own height is.
/// Its text and its glyph are never taller: the action key holds a line of
/// the style, and a close key is never under 20 points. So a bare notice
/// with an action and one without stand equally high, and a toast's card,
/// empty or not, is as high as one and its padding, in any one-line style
/// and any feel.
pub(crate) fn bare_height(
    look: Look,
    rd: &Rd<'_, lane::Measure>,
    cx: &mut MeasureCx<'_>,
    style: StyleId,
) -> f32 {
    let scale = cx.scale();
    // Empty text measures one line of the style.
    let line = cx.text("", style).size.height;
    // As a labeled button measures its key (`control::measure_labeled`).
    let key = look.layout(rd, Part::KEY);
    let action = (line + key.insets.top + key.insets.bottom).max(key.min.height);
    let close = glyph_key::side(look.layout(rd, Part::MICRO_KEY), IconSize::S16, scale);
    snap(action.max(close), scale)
}

/// The glyph a notice of `tone` shows.
const fn glyph(tone: Tone) -> Glyph {
    match tone {
        Tone::Positive => Glyph::Success,
        Tone::Negative => Glyph::Error,
        Tone::Warning => Glyph::Warning,
        Tone::Plain | Tone::Muted | Tone::Accent => Glyph::Info,
    }
}

/// The ink of a notice's glyph and text on its face of `tone`: the ink the
/// palette makes for that face, as a status chip's word takes.
///
/// It is the widget's, not the recipe's (the face is a sibling node, whose
/// returned ink the text cannot read): a theme's `NOTICE` recipes should
/// give these same inks, as both shipped themes' tests check. A muted
/// notice shares the plain face and takes the muted ink on it.
#[must_use]
pub const fn notice_ink(tone: Tone) -> Token {
    match tone {
        Tone::Plain => Token::Text,
        Tone::Muted => Token::Muted,
        Tone::Positive => Token::PositiveInk,
        Tone::Negative => Token::NegativeInk,
        Tone::Warning => Token::WarningInk,
        Tone::Accent => Token::AccentInk,
    }
}

/// A strip in the page that says one thing: a tone, its glyph, one line of
/// text, at most one action and a close key.
///
/// It takes its own height, so the app decides where the page may move:
/// mount it where there is room, or keep the room for it. Its face is the
/// theme's [`Part::NOTICE`] in the tone's finish, and its glyph and text
/// take the ink of that face. The text's style decides how a line too long
/// for the strip ends.
///
/// Its action is a [`Button`]; its close key a [`GlyphKey`] with the
/// feel's [`Glyph::Close`]: neither is offered unless given. As a
/// component, an equal notice is skipped whole, and a changed one builds
/// its own few nodes again. [`Self::bare`] is the content alone, for a
/// card that draws its own face.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, Marks, StateId};
/// use kui_text::StyleId;
/// use kui_widgets::{Notice, Tone, Ui};
///
/// kui_core::state! {
///     struct Saving {
///         failed: Local<bool>,
///     }
/// }
///
/// fn retry(_: &mut Saving, _: &mut Marks) {}
///
/// fn hide(saving: &mut Saving, marks: &mut Marks) {
///     saving.failed.set(marks, false);
/// }
///
/// fn view(ui: &mut Ui<'_>, saving: StateId<Saving>, style: StyleId) {
///     if *ui.read(&ui.state(saving).failed) {
///         ui.add(
///             Notice::new(Tone::Negative, "The last change was not saved.", style)
///                 .action("Try again", Action::on(saving, retry))
///                 .close(Action::on(saving, hide)),
///         );
///     }
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Notice<A = (), X = ()> {
    tone: Tone,
    text: Text,
    style: StyleId,
    action: Option<(Text, A)>,
    close: Option<X>,
    bare: bool,
}

impl Notice {
    /// A notice of `tone` saying `text` in `style`, with no action and no
    /// close key.
    #[must_use]
    pub fn new(tone: Tone, text: impl Into<Text>, style: StyleId) -> Self {
        Self {
            tone,
            text: text.into(),
            style,
            action: None,
            close: None,
            bare: false,
        }
    }
}

impl<A, X> Notice<A, X> {
    /// With an action: a key labelled `label`, in the notice's style, that
    /// runs `on_click`.
    #[must_use]
    pub fn action<B: Click>(self, label: impl Into<Text>, on_click: B) -> Notice<B, X> {
        Notice {
            tone: self.tone,
            text: self.text,
            style: self.style,
            action: Some((label.into(), on_click)),
            close: self.close,
            bare: self.bare,
        }
    }

    /// With a close key that runs `on_close`: the app hides the notice.
    #[must_use]
    pub fn close<Y: Click>(self, on_close: Y) -> Notice<A, Y> {
        Notice {
            tone: self.tone,
            text: self.text,
            style: self.style,
            action: self.action,
            close: Some(on_close),
            bare: self.bare,
        }
    }

    /// Its content alone, for a card that draws its own face (a toast): no
    /// face, no insets, and one height whatever it holds: as high as the
    /// taller of an action key in its style and a close key, in the feel's
    /// keys. Its style is a one-line one
    /// ([`TextStyle::single_line`](kui_text::TextStyle::single_line)): a
    /// text that wraps passes that height. Its glyph takes the tone's ink
    /// for a neutral face ([`Tone::ink`]) and its text the plain one, so the
    /// tone shows in the glyph.
    #[must_use]
    pub fn bare(mut self) -> Self {
        self.bare = true;
        self
    }
}

impl<A: Click, X: Click> Component for Notice<A, X> {
    fn view(&self, ui: &mut Ui<'_>) {
        if self.bare {
            ui.bare_cell(BareCell { style: self.style })
                .show(|ui| self.content(ui));
            return;
        }
        let behind = ParentData::NONE.with_align(SelfAlign::both(AlignSelf::Stretch));
        ui.stack().show(|ui| {
            ui.add(NoticeFace { tone: self.tone }.data(behind));
            ui.padding(NOTICE_INSETS).show(|ui| self.content(ui));
        });
    }
}

impl<A: Click, X: Click> Notice<A, X> {
    /// Its glyph, text, action and close key, in a row. On its own face
    /// both take that face's ink; bare, on a card's face, the tone shows in
    /// the glyph alone.
    fn content(&self, ui: &mut Ui<'_>) {
        let (mark, words) = if self.bare {
            let words = match self.tone {
                Tone::Muted => Token::Muted,
                _ => Token::Text,
            };
            (self.tone.ink(), words)
        } else {
            (notice_ink(self.tone), notice_ink(self.tone))
        };
        ui.row().gap(GAP).center().show(|ui| {
            ui.add(Icon::new(glyph(self.tone)).ink(mark));
            ui.add(
                Label::text(self.text.clone(), self.style)
                    .ink(words)
                    .flex(1),
            );
            if let Some((label, on_click)) = &self.action {
                ui.add(Button::labeled(label.clone(), self.style, *on_click));
            }
            if let Some(on_close) = self.close {
                ui.add(close_key(on_close));
            }
        });
    }
}

/// The key that closes a notice.
fn close_key<X: Click>(on_close: X) -> GlyphKey<X> {
    GlyphKey::new(Glyph::Close, CLOSE, on_close)
}

/// A bare notice's cell ([`Notice::bare`]): its content row, [`bare_height`]
/// high in `style` whatever it holds, as wide as it is let be. No face, so
/// no Paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BareCell {
    pub(crate) style: StyleId,
}

impl BareCell {
    /// Its node: a container's, drawing nothing.
    pub(crate) const fn spec() -> MountSpec {
        MountSpec::new(kinds::CONTAINER)
    }
}

/// [`BareCell`]'s body: Measure.
pub(crate) struct BareCellBody;

impl Body for BareCellBody {
    /// [`bare_height`] high within the constraints; its row is measured to
    /// that height, as wide as the constraints let it be.
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let cell = rd.widget::<BareCell>();
        let c = cx.constraints();
        let height = bare_height(cell.look, rd, cx, cell.widget.style)
            .max(c.min.height)
            .min(c.max.height);
        let row = Constraints {
            min: Size::new(c.min.width, height),
            max: Size::new(c.max.width, height),
        };
        let mut width = c.min.width;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            width = width.max(cx.measure(child, row).width);
        }
        c.constrain(Size::new(width, height))
    }
}

/// A notice's face: [`Part::NOTICE`] in its tone's finish, stretched behind
/// what the notice holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NoticeFace {
    tone: Tone,
}

impl Widget for NoticeFace {
    type Body = NoticeFaceBody;

    fn spec(&self) -> MountSpec {
        let chassis = Part::NOTICE.chassis();
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: chassis.reserve,
            rows: chassis.rows,
            ..MountSpec::new(kinds::NOTICE).segment(chassis.segment)
        }
    }

    fn make() -> NoticeFaceBody {
        NoticeFaceBody
    }
}

/// [`NoticeFace`]'s body: Paint only.
struct NoticeFaceBody;

impl Body for NoticeFaceBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::ZERO)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let face = rd.widget::<NoticeFace>();
        let look = face.look;
        let recipe = look.recipe(rd, Part::NOTICE, face.tone.finish());
        let Size { width, height } = cx.size();
        let _ink = paint_part(
            cx,
            look,
            PartDraw::new(recipe, State::Idle, [0.0, 0.0, width, height]),
        );
    }
}

/// What stands where there is nothing to show: a glyph, a title, a line of
/// text and at most one action, centred in the room it is given.
///
/// The text and the action are optional. A request's failed, offline and
/// stopped states use it, and an app shows it for an empty list.
///
/// ```
/// use kui_text::StyleId;
/// use kui_widgets::{EmptyView, Glyph, Ui};
///
/// fn view(ui: &mut Ui<'_>, title: StyleId, body: StyleId) {
///     ui.add(
///         EmptyView::new(Glyph::Search, "No results", title)
///             .text("Try another word.", body),
///     );
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct EmptyView<A = ()> {
    glyph: Glyph,
    title: (Text, StyleId),
    text: Option<(Text, StyleId)>,
    action: Option<(Text, StyleId, A)>,
}

impl EmptyView {
    /// `glyph` over `title` in `style`, with no text and no action.
    #[must_use]
    pub fn new(glyph: Glyph, title: impl Into<Text>, style: StyleId) -> Self {
        Self {
            glyph,
            title: (title.into(), style),
            text: None,
            action: None,
        }
    }
}

impl<A> EmptyView<A> {
    /// With a line of `text` in `style` under the title, in [`Token::Muted`].
    #[must_use]
    pub fn text(mut self, text: impl Into<Text>, style: StyleId) -> Self {
        self.text = Some((text.into(), style));
        self
    }

    /// With an action: a key labelled `label` in `style` that runs
    /// `on_click`.
    #[must_use]
    pub fn action<B: Click>(
        self,
        label: impl Into<Text>,
        style: StyleId,
        on_click: B,
    ) -> EmptyView<B> {
        EmptyView {
            glyph: self.glyph,
            title: self.title,
            text: self.text,
            action: Some((label.into(), style, on_click)),
        }
    }
}

impl<A: Click> Component for EmptyView<A> {
    fn view(&self, ui: &mut Ui<'_>) {
        // `()`: the key keeps its own type, never blocked.
        self.parts(ui, (), None::<fn(&mut Ui<'_>)>, None::<fn(&mut Ui<'_>)>);
    }
}

impl<A: Click> EmptyView<A> {
    /// Its parts, named in `ui`: what `words` names in its line's place
    /// when given (a request's reason, drawn from its cell), the action's
    /// key with the blocked look while `blocked` says so, and, given
    /// `beside`, a row holding the key and what `beside` names after it (a
    /// request's spinner beside its Retry).
    pub(crate) fn parts<B: BoolSource>(
        &self,
        ui: &mut Ui<'_>,
        blocked: B,
        words: Option<impl FnOnce(&mut Ui<'_>)>,
        beside: Option<impl FnOnce(&mut Ui<'_>)>,
    ) {
        ui.align(Align2::CENTER_CENTER).show(|ui| {
            ui.column().gap(GAP).center().hug().show(|ui| {
                ui.add(Icon::new(self.glyph).size(IconSize::S32).ink(Token::Muted));
                let (title, style) = &self.title;
                ui.add(Label::text(title.clone(), *style));
                if let Some(words) = words {
                    words(ui);
                } else if let Some((text, style)) = &self.text {
                    ui.add(Label::text(text.clone(), *style).ink(Token::Muted));
                }
                if let Some((label, style, on_click)) = &self.action {
                    let key = Button::labeled(label.clone(), *style, *on_click).blocked(blocked);
                    match beside {
                        Some(beside) => {
                            ui.row().gap(GAP).center().hug().show(|ui| {
                                ui.add(key);
                                beside(ui);
                            });
                        }
                        None => {
                            ui.add(key);
                        }
                    }
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each tone's glyph, and the ink a toned face gives it.
    #[test]
    fn a_tone_has_its_glyph_and_its_faces_ink() {
        let tones = [
            (Tone::Plain, Glyph::Info, Token::Text),
            (Tone::Muted, Glyph::Info, Token::Muted),
            (Tone::Accent, Glyph::Info, Token::AccentInk),
            (Tone::Positive, Glyph::Success, Token::PositiveInk),
            (Tone::Negative, Glyph::Error, Token::NegativeInk),
            (Tone::Warning, Glyph::Warning, Token::WarningInk),
        ];
        for (tone, mark, ink) in tones {
            assert_eq!((glyph(tone), notice_ink(tone)), (mark, ink), "{tone:?}");
        }
    }

    /// The key that closes a notice shows a glyph alone, so its name says
    /// what it does.
    #[test]
    fn the_close_key_says_what_it_does() {
        assert_eq!(close_key(()), GlyphKey::new(Glyph::Close, "Close", ()));
    }
}

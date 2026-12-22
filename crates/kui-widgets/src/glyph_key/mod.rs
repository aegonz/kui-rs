//! [`GlyphKey`]: a small key that shows one of the feel's glyphs.

use std::marker::PhantomData;

use kui_core::input::{CursorIcon, Event, Handled};
use kui_core::layout::Size;
use kui_core::node::{LaneBits, MountSpec};
use kui_core::phase::{Body, CursorCx, EventCx, MeasureCx, PAINT, PaintCx, Rd, lane};

use crate::button::{Click, Interaction};
use crate::control::{control_cursor, control_spec};
use crate::feel::{Finish, Layout, Part, PartDraw, paint_part};
use crate::icon::{Glyph, IconSize, paint_icon};
use crate::kinds;
use crate::look::{WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

/// The Paint lane, marked when the key's look changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);
/// The smallest side of a key, in points, whatever its recipe's room: a
/// control's hit target is never under 20 by 20.
const MIN_SIDE: f32 = 20.0;

/// A key's side, in points: its glyph of `size` and its recipe's vertical
/// insets, at least the recipe's least width and height and [`MIN_SIDE`],
/// rounded to whole device pixels at `scale`. A bare notice reads it for
/// its close key, held or not.
pub(crate) fn side(layout: &Layout, size: IconSize, scale: f32) -> f32 {
    let inset = layout.insets.top + layout.insets.bottom;
    let points = (size.points() + inset)
        .max(layout.min.width)
        .max(layout.min.height)
        .max(MIN_SIDE);
    (points * scale).round() / scale
}

/// A small square key showing one of the feel's [`Glyph`]s: a close key,
/// a clear key.
///
/// It draws [`Part::MICRO_KEY`] with the glyph on it, in the ink the key's
/// face gives, and runs `on_click` as a button does: a press and a release
/// on it, or Space or Enter while it has the focus, from its own node
/// ([`Click::click_from`]), so an action that acts on where it was run (a
/// dialog's or a pop-up's guard) works in it. Its face does not move:
/// hover and press change its look in the input's own frame. Under a feel
/// that names no icons it is a blank key, so give it a label nearby where
/// a theme may have none.
///
/// It has no word of its own to show, so it takes its **name** when it is
/// made: what it does, in the user's language ("Close"). Nothing reads it
/// yet: a test, a tip, a web page and a screen reader will. A name that is
/// not a constant is made once in the app's state, never in a view
/// ([`Text`]).
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, Marks, StateId};
/// use kui_widgets::{Glyph, GlyphKey, Ui};
///
/// kui_core::state! {
///     struct Banner {
///         shown: Local<bool>,
///     }
/// }
///
/// fn hide(banner: &mut Banner, marks: &mut Marks) {
///     banner.shown.set(marks, false);
/// }
///
/// fn view(ui: &mut Ui<'_>, banner: StateId<Banner>) {
///     ui.add(GlyphKey::new(Glyph::Close, "Close", Action::on(banner, hide)));
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphKey<C = ()> {
    glyph: Glyph,
    /// What it does, in words: nothing on the screen says it.
    name: Text,
    on_click: C,
    size: IconSize,
    enabled: bool,
}

impl<C: Click> GlyphKey<C> {
    /// A key showing `glyph` at 16 points, called `name`, running
    /// `on_click`.
    #[must_use]
    pub fn new(glyph: Glyph, name: impl Into<Text>, on_click: C) -> Self {
        Self {
            glyph,
            name: name.into(),
            on_click,
            size: IconSize::S16,
            enabled: true,
        }
    }

    /// With its glyph at `size`: the key grows to hold it.
    #[must_use]
    pub const fn size(mut self, size: IconSize) -> Self {
        self.size = size;
        self
    }

    /// Enabled or not: a disabled key draws disabled and runs nothing.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

impl<C: Click> Widget for GlyphKey<C> {
    type Body = GlyphKeyBody<C>;

    fn spec(&self) -> MountSpec {
        // The chassis' property rows are reserved though a still face
        // writes none, so a press motion added later needs no remount.
        let mut spec = control_spec(
            kinds::GLYPH_KEY,
            Part::MICRO_KEY.chassis(),
            0,
            self.enabled,
            None,
        );
        spec.reserve = spec.reserve.glyph_run(1);
        spec
    }

    fn make() -> GlyphKeyBody<C> {
        GlyphKeyBody {
            interaction: Interaction::default(),
            key: PhantomData,
        }
    }
}

/// [`GlyphKey`]'s body: its interaction state.
pub struct GlyphKeyBody<C> {
    interaction: Interaction,
    key: PhantomData<fn() -> C>,
}

impl<C: Click> Body for GlyphKeyBody<C> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let key = rd.widget::<GlyphKey<C>>();
        let side = side(key.look.layout(rd, Part::MICRO_KEY), key.size, cx.scale());
        cx.constraints().constrain(Size::new(side, side))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let key = rd.widget::<GlyphKey<C>>();
        let look = key.look;
        if !key.enabled && !cx.is_recheck() {
            self.interaction.release();
        }
        let recipe = look.recipe(rd, Part::MICRO_KEY, Finish::Neutral);
        let ring = if self.interaction.ring(key.enabled) {
            Part::MICRO_KEY
                .ring()
                .map(|ring| look.recipe(rd, ring, Finish::Neutral))
        } else {
            None
        };
        let state = self.interaction.state(key.enabled);
        let Size { width, height } = cx.size();
        let rect = [0.0, 0.0, width, height];
        let ink = paint_part(cx, look, PartDraw::new(recipe, state, rect).ring(ring));
        if ink == Token::Clear {
            return;
        }
        // Under a feel with no icons the key is blank.
        if let Some(roles) = look.glyphs(rd) {
            let id = roles.icon(key.glyph);
            let _drawn = paint_icon(cx, rect, id, roles.weights(), key.size, look.paint(ink));
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(key) = cx.widget::<GlyphKey<C>>() else {
            return Handled::No;
        };
        let (enabled, on_click) = (key.enabled, key.on_click);
        let out = self.interaction.event(event, enabled, cx.size());
        if out.capture {
            cx.capture();
        }
        if out.changed {
            let node = cx.node();
            cx.lease().dirty(node, PAINT_LANE);
        }
        if out.activate {
            let node = cx.node();
            on_click.click_from(cx.lease(), node);
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let key = cx.widget::<GlyphKey<C>>()?;
        Some(control_cursor(key.enabled))
    }
}

//! The highlight: one `MENU_ITEM` face under the rows, moved by a row
//! write.
//!
//! Its Paint draws the face once, at the top of a row of its own; its Props
//! puts that row on the highlighted row ([`super::list::highlighted`]), or
//! makes it see-through when there is none. Every row that can be picked
//! is [`super::ITEM_HEIGHT`] high, so the recording never changes: a
//! highlight step is its Props and one row write. Its Props reads who is in
//! charge, and the scroll's offset only while the pointer is.

use kui_core::layout::Size;
use kui_core::node::{MountSpec, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, PropsCx, Rd, StateId, lane};
use kui_records::{RowIndex, RowKind as RecordRowKind, RowLocal};

use super::list::{PortView, RowsRef, Sizing, highlighted};
use super::{INSET, ITEM_HEIGHT, MenuState, RowMask};
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::WidgetProps;
use crate::scroll::{ScrollAxes, ScrollModel};
use crate::widget::Widget;

/// The highlight's props.
#[derive(Debug, PartialEq)]
pub(crate) struct Highlight {
    pub(crate) st: StateId<MenuState>,
    pub(crate) rows: RowsRef,
    pub(crate) size: Sizing,
    pub(crate) enabled: RowMask,
}

impl Widget for Highlight {
    type Body = HighlightBody;

    fn spec(&self) -> MountSpec {
        let chassis = Part::MENU_ITEM.chassis();
        MountSpec {
            reserve: chassis.reserve,
            rows: 1,
            ..MountSpec::new(kinds::MENU_HIGHLIGHT).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        }
    }

    fn make() -> HighlightBody {
        HighlightBody { last: None }
    }
}

/// The highlight's body: the row it last wrote, so an unchanged row is not
/// written again.
pub(crate) struct HighlightBody {
    last: Option<RowLocal>,
}

impl Body for HighlightBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let highlight = rd.widget::<Highlight>();
        let width = highlight.size.width(&highlight.rows.0, cx);
        Size::new(width, highlight.rows.0.layout.height())
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let highlight = rd.widget::<Highlight>();
        let look = highlight.look;
        let Some(row) = cx.row(0) else {
            return;
        };
        let width = cx.size().width;
        let recipe = look.recipe(rd, Part::MENU_ITEM, Finish::Neutral);
        let part = PartDraw::new(
            recipe,
            State::Hover,
            [INSET, 0.0, (width - INSET).max(INSET), ITEM_HEIGHT],
        );
        cx.group(row, |cx| {
            let _ink = paint_part(cx, look, part);
        });
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let highlight = rd.widget::<Highlight>();
        let state = rd.state(highlight.st);
        let in_charge = *rd.local(&state.in_charge);
        // The scroll's cells are read only while the pointer is in charge:
        // with the keys, a scroll leaves the highlight where it is.
        let port = if matches!(in_charge, super::InCharge::Pointer(_)) {
            PortView::of(state.scroll.shown(rd, ScrollAxes::Vertical))
        } else {
            PortView {
                offset: 0.0,
                height: 0.0,
            }
        };
        let layout = &highlight.rows.0.layout;
        let shown = highlighted(in_charge, port, layout, highlight.enabled);
        let Some(row_id) = cx.row(0) else {
            return;
        };
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let top = shown
            .and_then(|row| layout.span(row))
            .map_or(0.0, |[top, _]| top);
        let mut next = RowLocal::new(parent, RecordRowKind::Affine).with_translation(0.0, top);
        if shown.is_none() {
            next.opacity = 0.0;
        }
        if cx.full() || self.last != Some(next) {
            cx.delta().write_row(row_id, next);
            self.last = Some(next);
        }
    }
}

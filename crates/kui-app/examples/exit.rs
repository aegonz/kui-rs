//! A window where a click on the button changes the chart.
//!
//! `cargo run -p kui-app --release --example exit`
//!
//! One root body draws a button and twelve bars as quads on the point grid,
//! under a root row that scales points to device pixels. A down on the
//! button writes the chart's cell through `EventCx::update`, and the frame
//! that dispatches the down paints the bars at their new heights.
//!
//! The scene writes its own records (`PaintCx::delta`) until bodies paint
//! through the paint API. It takes its scale from the first viewport, so on
//! a display of another scale it draws at the old one. Its window does not
//! resize, because a window's retained target keeps its first size.

use std::process::ExitCode;

use kui_app::{WindowOptions, run};
use kui_core::cells::Local;
use kui_core::input::{Event, Handled};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{Body, EventCx, Lease, PaintCx, Rd, StateId, lane};
use kui_records::{
    DeltaFlags, FrameDelta, Layer, Paint, PropId, QuadRec, RowIndex, RowKind, RowLocal,
    SegmentHeader, SegmentId,
};
use kui_types::{Color, Size};

/// The bars in the chart.
pub const BARS: usize = 12;
/// The button's rect, in points: left, top, right, bottom.
pub const BUTTON: [f32; 4] = [40.0, 40.0, 200.0, 88.0];
/// The bars' baseline, in points.
pub const BASE: f32 = 520.0;
/// The button's colour.
const BUTTON_COLOR: Color = Color::rgb(70, 130, 230);
/// The bars' colour.
pub const BAR_COLOR: Color = Color::rgb(90, 200, 120);

kui_core::state! {
    /// The chart's cell: how many clicks it has taken.
    pub struct Chart {
        clicks: Local<u32>,
    }
}

/// The button and the chart.
pub struct Exit {
    /// Device pixels per point, from the first viewport.
    scale: f32,
    /// The chart's cell, set up before the first frame.
    chart: Option<StateId<Chart>>,
    /// The clicks the bars on glass show.
    drawn: Option<u32>,
}

impl Exit {
    /// The scene at `scale` device pixels per point.
    pub const fn new(scale: f32) -> Self {
        Self {
            scale,
            chart: None,
            drawn: None,
        }
    }

    /// The clicks the bars on glass show (`None` before the first frame).
    pub const fn drawn(&self) -> Option<u32> {
        self.drawn
    }

    /// Bar `index`'s rect in points after `clicks` clicks: every click
    /// moves every bar.
    pub fn bar(index: usize, clicks: u32) -> [f32; 4] {
        let index = index as u32;
        let height = 40 + (index * 37 + clicks * 53 + index * clicks * 11) % 360;
        let left = 40.0 + 40.0 * index as f32;
        [left, BASE - height as f32, left + 32.0, BASE]
    }

    fn segment(delta: &mut FrameDelta, index: u32, quads: &[QuadRec]) {
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(index, 0).expect("a small segment"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: u64::from(index),
            clip_group: 0,
        });
        segment.push(quads);
        segment.finish();
    }
}

impl Body for Exit {
    /// A full frame writes the root row, the button and the bars; a later
    /// one rewrites the bars when the clicks changed.
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let clicks = self.chart.map_or(0, |st| *rd.local(&rd.state(st).clicks));
        let full = cx.full();
        let delta = cx.delta();
        if full {
            delta.flags.insert(DeltaFlags::FULL);
            let row = RowLocal::new(None, RowKind::Affine).with_affine([
                [self.scale, 0.0],
                [0.0, self.scale],
                [0.0, 0.0],
            ]);
            delta.write_row(PropId::new(0, 0).expect("row 0"), row);
            let button = QuadRec::new(BUTTON, Paint::Literal(BUTTON_COLOR), RowIndex::ZERO);
            Self::segment(delta, 0, &[button]);
        }
        if full || self.drawn != Some(clicks) {
            let bars: [QuadRec; BARS] = std::array::from_fn(|index| {
                QuadRec::new(
                    Self::bar(index, clicks),
                    Paint::Literal(BAR_COLOR),
                    RowIndex::ZERO,
                )
            });
            Self::segment(delta, 1, &bars);
            self.drawn = Some(clicks);
        }
    }

    /// A down on the button counts a click.
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let (Event::Down { at, .. }, Some(st)) = (*event, self.chart) else {
            return Handled::No;
        };
        let [left, top, right, bottom] = BUTTON;
        if !((left..right).contains(&at.x) && (top..bottom).contains(&at.y)) {
            return Handled::No;
        }
        cx.update(st, |chart, marks| {
            chart.clicks.edit(marks, |clicks| *clicks += 1)
        });
        Handled::Yes
    }
}

/// Give the scene its cell, and let its root take the pointer.
pub fn setup(lease: &mut Lease<'_>, root: NodeId) {
    let st = lease.insert_state(|cx| Chart {
        clicks: cx.local(0),
    });
    lease.body_mut::<Exit>(root).expect("the scene").chart = Some(st);
    lease
        .set_flags(root, NodeFlags::POINTER)
        .expect("the root takes the pointer");
}

fn main() -> ExitCode {
    let options = WindowOptions {
        title: "kui: click the button".to_owned(),
        size: Size::new(560.0, 560.0),
        background: Color::rgb(24, 24, 28),
        ..WindowOptions::default()
    };
    let opened = run(
        options,
        |viewport| Exit::new(viewport.scale),
        |window| {
            let root = window.root();
            setup(&mut window.lease(), root);
        },
    );
    match opened {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("exit: {error}");
            ExitCode::FAILURE
        }
    }
}

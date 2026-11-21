//! A window where a click on the button changes the chart.
//!
//! `cargo run -p kui-app --release --example exit`
//!
//! One root body paints a button and twelve bars as quads on the point
//! grid (`PaintCx::fill_rect`), in points: the window's root row scales
//! them to device pixels. A down on the button writes the chart's cell
//! through `EventCx::update`, and the frame that dispatches the down
//! paints the bars at their new heights. The window opens at a fixed size.

use std::process::ExitCode;

use kui_app::{WindowOptions, run};
use kui_core::cells::Local;
use kui_core::input::{Event, Handled};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{Body, EventCx, Lease, PaintCx, Rd, StateId, lane};
use kui_records::Paint;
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
#[derive(Default)]
pub struct Exit {
    /// The chart's cell, set up before the first frame.
    chart: Option<StateId<Chart>>,
    /// The clicks the bars on glass show.
    drawn: Option<u32>,
}

impl Exit {
    /// The scene, before its cell is set up.
    pub const fn new() -> Self {
        Self {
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
}

impl Body for Exit {
    /// The button and the bars at the chart's clicks: a click re-records
    /// the root's segment.
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let clicks = self.chart.map_or(0, |st| *rd.local(&rd.state(st).clicks));
        cx.fill_rect(BUTTON, Paint::Literal(BUTTON_COLOR));
        for index in 0..BARS {
            cx.fill_rect(Self::bar(index, clicks), Paint::Literal(BAR_COLOR));
        }
        self.drawn = Some(clicks);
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
        |_viewport| Exit::new(),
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

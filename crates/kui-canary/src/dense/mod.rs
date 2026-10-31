//! The dense chart B1-B4 share, and the data sources it samples.

pub mod chart;
pub mod deck;
pub mod feed;
pub mod paint;
pub mod replay;
pub mod scrub;

use std::sync::Arc;
use std::time::Instant;

use kui::component::{AnyView, DirtyKind};
use kui::interaction::ElementId;
use kui::style::Color;
use kui::{DirtyRegistry, DynView, HStack, LayoutModifiers, RectView, VStack, VisualModifiers};
use parking_lot::Mutex;

use self::chart::DenseChart;
use self::scrub::ScrubTrack;
use crate::chart::model::ChartModelReplica;
use crate::chrome::{self, ChromeHandles};

/// The newest bars a chart keeps resident (`workloads.md` §5 B1).
pub const RESIDENT_BARS: usize = 4_000;
/// Charts per grid row.
pub const GRID_COLUMNS: usize = 3;
/// Charts per row of a replay group (B3 and B4's 2x2 grid).
pub const GROUP_COLUMNS: usize = 2;

const MAX_STAMPS: usize = 1 << 20;

/// What a dense chart samples on every paint and pointer move.
pub trait ChartData: Send + Sync {
    /// A clone of the model as of the newest publication, and that
    /// publication's sequence: the first of client-app's per-paint clones.
    fn sample(&self) -> (ChartModelReplica, u64);
    /// Bars the chart may pan across, counted from the newest.
    fn resident(&self) -> usize {
        RESIDENT_BARS
    }
    /// Mark `id` for paint on every publication (called at mount).
    fn attach(&self, registry: Arc<DirtyRegistry>, id: ElementId);
    /// Stop marking `id` (called at unmount).
    fn detach(&self, id: ElementId);
    /// The chart reached its oldest resident bar. A source that backfills
    /// loads an older page; the default ignores it.
    fn request_backfill(&self) {}
}

/// The mounted charts a source marks for paint.
#[derive(Default)]
pub struct Targets(Mutex<Vec<(Arc<DirtyRegistry>, ElementId)>>);

impl Targets {
    /// Mark `id` on every publication.
    pub fn attach(&self, registry: Arc<DirtyRegistry>, id: ElementId) {
        let mut targets = self.0.lock();
        targets.retain(|(_, existing)| *existing != id);
        targets.push((registry, id));
    }

    /// Stop marking `id`.
    pub fn detach(&self, id: ElementId) {
        self.0.lock().retain(|(_, existing)| *existing != id);
    }

    /// Mark every target for paint, under the lock: no copy of the list.
    pub fn notify(&self) {
        for (registry, id) in self.0.lock().iter() {
            registry.mark_dirty_with_kind(*id, DirtyKind::Paint);
        }
    }
}

/// `kui_frame::timings::stamp_ns` of every publish, capped at 2^20.
#[derive(Default)]
pub struct Stamps(Mutex<Vec<u64>>);

impl Stamps {
    /// Stamp a publish now.
    pub fn push_now(&self) {
        let mut stamps = self.0.lock();
        if stamps.len() < MAX_STAMPS {
            stamps.push(kui_frame::timings::stamp_ns(Instant::now()));
        }
    }

    /// The stamps so far.
    pub fn to_vec(&self) -> Vec<u64> {
        self.0.lock().clone()
    }
}

/// `charts` in rows of `columns`, each chart and row filling its share.
fn chart_rows(charts: Vec<DenseChart>, columns: usize) -> Vec<Box<dyn AnyView>> {
    let mut rows: Vec<Box<dyn AnyView>> = Vec::new();
    let mut cells: Vec<Box<dyn AnyView>> = Vec::with_capacity(columns);
    for chart in charts {
        cells.push(Box::new(
            DynView::new(Box::new(chart)).fill_width().fill_height(),
        ));
        if cells.len() == columns {
            rows.push(Box::new(
                HStack::new(std::mem::take(&mut cells))
                    .spacing(4.0)
                    .fill_width()
                    .fill_height(),
            ));
        }
    }
    if !cells.is_empty() {
        rows.push(Box::new(
            HStack::new(cells).spacing(4.0).fill_width().fill_height(),
        ));
    }
    rows
}

/// B1's window: the top bar, `charts` in rows of three, the status bar.
pub fn dense_workspace(charts: Vec<DenseChart>, handles: &ChromeHandles) -> Box<dyn AnyView> {
    Box::new(
        VStack::new((
            DynView::new(chrome::top_bar(handles)),
            VStack::new(chart_rows(charts, GRID_COLUMNS))
                .spacing(4.0)
                .fill_width()
                .fill_height(),
            DynView::new(chrome::status_bar()),
        ))
        .spacing(2.0)
        .background(RectView::new().fill(Color::rgb(0x0e, 0x0e, 0x16))),
    )
}

/// B3 and B4's window: the top bar, `charts` in rows of two, the scrub
/// track across the full width, the status bar.
pub fn group_workspace(
    charts: Vec<DenseChart>,
    track: ScrubTrack,
    handles: &ChromeHandles,
) -> Box<dyn AnyView> {
    Box::new(
        VStack::new((
            DynView::new(chrome::top_bar(handles)),
            VStack::new(chart_rows(charts, GROUP_COLUMNS))
                .spacing(4.0)
                .fill_width()
                .fill_height(),
            DynView::new(Box::new(track)).fill_width(),
            DynView::new(chrome::status_bar()),
        ))
        .spacing(2.0)
        .background(RectView::new().fill(Color::rgb(0x0e, 0x0e, 0x16))),
    )
}

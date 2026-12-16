//! The frames of `kui-render-bench ab`'s `widgets/menu_hover_*` workloads
//! and perfcheck's `widgets/menu_hover_40` (design 1.4 §10, M2), and the
//! window `render/band_menu_40` draws. Not API.
//!
//! A menu is open over a small page, and each frame moves the pointer to
//! the next row it shows, there and back. Each frame asserts what it did,
//! the positive control its row rests on: the highlight's Props alone, one
//! row write and no segment. A frame that did less stops the run instead
//! of reading as faster.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{Input, Pending, Point, Stamp};
use kui_core::layout::EdgeInsets;
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId, TextConfig,
};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta, RowWrite};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};

use super::{END_PADDING, ITEM_HEIGHT, MenuItem, MenuItems, MenuList};
use crate::popup::Anchor;
use crate::{Button, Component, Popover, Popup, PopupState, Ui};

/// The window: 400 x 1,200 pixels at 1x, room for a 40-row menu whole.
const VIEW: (u32, u32, f32) = (400, 1_200, 1.0);
/// The time between frames.
const FRAME: Duration = Duration::from_micros(6_061);
/// The most frames the opening may take to come to rest.
const SETTLE: usize = 240;
/// Where the pointer sits across a row, from the port's left edge.
const ACROSS: f32 = 40.0;

/// The labels the rows take in turn.
const LABELS: [&str; 6] = [
    "Open",
    "Save as copy",
    "Close",
    "Rename",
    "Move to trash",
    "Share",
];

kui_core::state! {
    /// [`MenuHoverLoad`]'s page.
    struct MenuPage {
        menu: Local<PopupState>,
    }
}

fn press(_cx: &mut ActionCx<'_>, _st: StateId<MenuPage>, (): (), (): ()) {}

fn pick(_cx: &mut ActionCx<'_>, _st: StateId<MenuPage>, (): (), _value: u32) {}

/// A button and the menu it opens.
#[derive(PartialEq)]
struct MenuScreen {
    st: StateId<MenuPage>,
    items: MenuItems<u32>,
    style: StyleId,
}

impl Component for MenuScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let page = ui.state(self.st);
        let menu = *ui.read(&page.menu);
        ui.column().show(|ui| {
            let Some(anchor) = ui.add(Button::new(Action::new(self.st, (), press))) else {
                return;
            };
            let closed = PopupState::closer(MenuPage::menu(self.st));
            ui.popup(&menu, Popup::menu(Anchor::node(anchor), closed))
                .show(|ui| {
                    ui.popover(Popover::new().padding(EdgeInsets::ZERO))
                        .show(|ui| {
                            let list = MenuList::new(
                                &self.items,
                                self.style,
                                Action::new(self.st, (), pick),
                            );
                            ui.add(list);
                        });
                });
        });
    }
}

/// A frame's visits: Build, Measure, Place, Paint and Props.
fn lanes(v: Visits) -> [u64; 5] {
    [
        v.lane(BUILD),
        v.lane(MEASURE),
        v.lane(PLACE),
        v.lane(PAINT),
        v.lane(PROPS),
    ]
}

/// A menu of `count` rows open over a small page, and its hover frame.
pub struct MenuHoverLoad {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    now: Instant,
    /// The middle of each row the port shows whole, in the window, top to
    /// bottom.
    middles: Vec<Point>,
    /// The row the pointer is on, and the way it goes next.
    at: usize,
    down: bool,
    /// Every row the frames before the first timed one wrote, in order:
    /// [`Self::full`] writes them beside the replay.
    kept: Vec<RowWrite>,
}

impl MenuHoverLoad {
    /// A menu of `count` rows (no separator), its text shaped from
    /// `fonts`, opened and come to rest.
    ///
    /// # Panics
    ///
    /// When the opening does not come to rest, the rows' node does not
    /// take the focus, or the port shows fewer than two rows.
    #[must_use]
    pub fn new(count: u32, fonts: Arc<FontLibrary>) -> Self {
        Self::with_view(count, fonts, VIEW)
    }

    /// [`Self::new`] in a window of `view`: its width and height in pixels
    /// and its scale.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    #[must_use]
    pub fn with_view(count: u32, fonts: Arc<FontLibrary>, view: (u32, u32, f32)) -> Self {
        let mut styles = DeclaredStyles::new();
        let style = styles.declare(&TextStyle::default().font_size(13.0));
        let config = Config {
            nodes: 1_024,
            rows: 512,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(view.0, view.1, view.2);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = crate::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| MenuPage {
                menu: cx.local(PopupState::new()),
            });
            (themes, st)
        };
        let items = MenuItems::new((0..count).map(|i| {
            let label = LABELS[i as usize % LABELS.len()];
            MenuItem::new(label, i)
        }));
        let screen = MenuScreen { st, items, style };
        let mut load = Self {
            phases: unrooted.root(themes.root(screen)),
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            pending: Pending::new(),
            now: Instant::now(),
            middles: Vec::new(),
            at: 0,
            down: true,
            kept: Vec::new(),
        };
        load.settle();
        load.phases
            .lease()
            .update(st, |page, marks| page.menu.edit(marks, PopupState::open));
        load.settle();
        let rows = load.phases.focused().expect("the open menu has the focus");
        let port = (load.phases.nodes().ancestors(rows).nth(1)).expect("the rows sit in a port");
        let [_, _, _, port_h] = load.phases.rect(port).expect("mounted");
        let origin = load.origin(port);
        load.middles = (0..count)
            .map(|i| {
                let top = END_PADDING + i as f32 * ITEM_HEIGHT;
                (top, top + ITEM_HEIGHT)
            })
            .take_while(|&(_, bottom)| bottom <= port_h)
            .map(|(top, _)| Point::new(origin.x + ACROSS, origin.y + top + ITEM_HEIGHT / 2.0))
            .collect();
        assert!(
            load.middles.len() >= 2,
            "the port shows {} rows whole",
            load.middles.len()
        );
        load
    }

    /// The rows the pointer moves over: those the port shows whole.
    #[must_use]
    pub fn shown(&self) -> usize {
        self.middles.len()
    }

    /// The window as it stands, as one FULL delta for a drawing side.
    ///
    /// [`Phases::replay`], then the rows the frames before the first timed
    /// one wrote, which the replay does not (node-owned rows: the
    /// pop-up's motion, the highlight's place).
    #[must_use]
    pub fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        self.phases.replay(&mut delta);
        for write in &self.kept {
            delta.write_row(write.id, write.row);
        }
        delta
    }

    /// The last frame's delta.
    #[must_use]
    pub const fn delta(&self) -> &FrameDelta {
        &self.delta
    }

    /// One frame and its re-test at the next sample; its visits.
    fn run(&mut self) -> Visits {
        self.now += FRAME;
        self.delta.reset();
        let before = self.phases.visits();
        self.phases.frame_sampled(false, self.now, &mut self.delta);
        let visits = self.phases.visits().since(before);
        self.phases.rehover(self.now);
        visits
    }

    /// Frames until one does nothing.
    fn settle(&mut self) {
        for _ in 0..SETTLE {
            let v = self.run();
            self.kept.extend_from_slice(self.delta.rows());
            self.phases.dispatch(&mut self.pending, self.now);
            if lanes(v) == [0; 5] && self.delta.rows().is_empty() {
                return;
            }
        }
        panic!("the menu did not come to rest in {SETTLE} frames");
    }

    /// `node`'s origin in the window: its and its ancestors' offsets, and
    /// the offsets its ancestors give their children.
    fn origin(&self, node: NodeId) -> Point {
        let mut at = Point::new(0.0, 0.0);
        for (i, hop) in self.phases.nodes().ancestors(node).enumerate() {
            let [x, y, _, _] = self.phases.rect(hop).expect("mounted");
            at = Point::new(at.x + x, at.y + y);
            if i > 0 {
                let [dx, dy] = self.phases.child_offset(hop);
                at = Point::new(at.x + dx, at.y + dy);
            }
        }
        at
    }

    /// One timed frame: the pointer moves to the next row shown, then the
    /// frame runs; checked.
    ///
    /// # Panics
    ///
    /// When the frame did other work than the highlight's step.
    pub fn frame(&mut self) -> Visits {
        let last = self.middles.len() - 1;
        if self.at == last {
            self.down = false;
        } else if self.at == 0 {
            self.down = true;
        }
        self.at = if self.down { self.at + 1 } else { self.at - 1 };
        self.pending.push(Input::Move {
            at: self.middles[self.at],
            stamp: Stamp::at(self.now),
        });
        self.phases.dispatch(&mut self.pending, self.now);
        let v = self.run();
        assert_eq!(
            lanes(v),
            [0, 0, 0, 0, 1],
            "a hover step to row {}: the highlight's Props alone",
            self.at
        );
        assert_eq!(self.delta.rows().len(), 1, "one row write: the highlight's");
        assert!(self.delta.segments().is_empty(), "no segment written");
        v
    }
}

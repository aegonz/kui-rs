//! Pop-ups declared through `kui_widgets::Ui::popup` in a window: the
//! outside press, the cancel, the window's loss of key, Tab in a menu, the
//! reopen, a late dismissal, one call's pop-ups in two rows and the motion
//! mode, each through the harness's input.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use kui_app::testing::{BlurCause, Env, Harness, KeyCode, KeyEdge, Modifiers};
use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::input::NamedKey;
use kui_core::layout::Size;
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{Action, ActionCx, Config, Marks, Phases, StateId};
use kui_host::event::WindowEvent;
use kui_records::{FrameDelta, PropId, RowLocal};
use kui_text::StyleId;
use kui_theme_rubber::RUBBER_POPUP_METRICS;
use kui_widgets::popup::{Anchor, Reason};
use kui_widgets::{Button, Component, Dismissed, Popup, PopupState, Spacer, Ui};

kui_core::state! {
    /// A page with a pop-up, the button that toggles it and another.
    struct Page {
        open: Local<PopupState>,
        /// The other button's presses.
        presses: Local<u32>,
        /// The last dismissal heard.
        heard: Local<Option<Reason>>,
        /// Whether a dismissal closes the pop-up (a sheet's owner may
        /// decline its cancel).
        closes: Local<bool>,
        /// The second row's pop-up ([`Kind::Rows`]).
        other: Local<PopupState>,
    }
}

/// Which pop-up the page declares.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Menu,
    Popover,
    List,
    Sheet,
    /// A sheet whose Enter runs the page's press (its confirm), with no
    /// control in it, so Enter reaches its root.
    SheetEnter,
    /// Two rows, each a plain container with a button and a list from one
    /// call: the first row's is `open`, the second's `other`.
    Rows,
}

fn toggle(page: &mut Page, marks: &mut Marks) {
    page.open.edit(marks, PopupState::toggle);
}

fn press(page: &mut Page, marks: &mut Marks) {
    page.presses.edit(marks, |presses| *presses += 1);
}

/// A pop-up item's pick: the press, and its pop-up closes.
fn pick(page: &mut Page, marks: &mut Marks) {
    page.presses.edit(marks, |presses| *presses += 1);
    page.open.edit(marks, PopupState::close);
}

fn dismissed(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), heard: Dismissed) {
    cx.update(st, |page, marks| {
        page.heard.set(marks, Some(heard.reason));
        if *page.closes.current() {
            page.open.edit(marks, |open| {
                open.dismissed(heard.generation);
            });
        }
    });
}

/// A row's dismissal: as [`dismissed`], for row `row`'s state.
fn row_dismissed(cx: &mut ActionCx<'_>, st: StateId<Page>, row: u8, heard: Dismissed) {
    cx.update(st, |page, marks| {
        page.heard.set(marks, Some(heard.reason));
        let state = if row == 0 {
            &mut page.open
        } else {
            &mut page.other
        };
        state.edit(marks, |open| {
            open.dismissed(heard.generation);
        });
    });
}

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    style: StyleId,
    kind: Kind,
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        if self.kind == Kind::Rows {
            self.rows(ui);
            return;
        }
        let st = self.st;
        let open = *ui.read(&ui.state(st).open);
        let style = self.style;
        ui.column().show(|ui| {
            // A stop before the toggle, so Tab and Shift-Tab from it differ.
            ui.add(Button::labeled("First", style, Action::on(st, press)));
            let anchor = ui.add(Button::labeled("Open", style, Action::on(st, toggle)));
            // Room under the toggle for its pop-up's panel: the other
            // button is outside it.
            ui.add(Spacer::height(GAP));
            ui.add(Button::labeled("Page", style, Action::on(st, press)));
            let Some(anchor) = anchor else {
                return;
            };
            let on_dismiss = Action::new(st, (), dismissed);
            if self.kind == Kind::SheetEnter {
                let popup = Popup::sheet(on_dismiss).on_enter(Action::on(st, press), true);
                ui.popup(&open, popup).show(|ui| {
                    ui.add(Spacer::fixed(Size::new(PANEL[0], PANEL[1])));
                });
                return;
            }
            let anchor = Anchor::node(anchor);
            let popup = match self.kind {
                Kind::Menu => Popup::menu(anchor, on_dismiss),
                Kind::Popover => Popup::popover(anchor, on_dismiss),
                Kind::List | Kind::Rows => Popup::list(anchor, on_dismiss),
                Kind::Sheet | Kind::SheetEnter => Popup::sheet(on_dismiss),
            };
            // Its panel is the item and room beside it, which takes no
            // press of its own.
            ui.popup(&open, popup).show(|ui| {
                ui.add(Button::labeled("Item", style, Action::on(st, pick)));
                ui.add(Spacer::fixed(Size::new(PANEL[0], PANEL[1])));
            });
        });
    }
}

impl PageView {
    /// [`Kind::Rows`]: one call declares each row's list, keyed by its row.
    /// A list keeps the focus in the page, so neither row's closes the
    /// other's.
    fn rows(&self, ui: &mut Ui<'_>) {
        let st = self.st;
        let style = self.style;
        let first = *ui.read(&ui.state(st).open);
        let second = *ui.read(&ui.state(st).other);
        ui.column().show(|ui| {
            for (row, state) in [(0_u8, first), (1, second)] {
                ui.row().key(u64::from(row)).show(|ui| {
                    let Some(anchor) = ui.add(Button::labeled("Row", style, Action::on(st, press)))
                    else {
                        return;
                    };
                    let on_dismiss = Action::new(st, row, row_dismissed);
                    ui.popup(&state, Popup::list(Anchor::node(anchor), on_dismiss))
                        .key(u64::from(row))
                        .show(|ui| {
                            ui.add(Spacer::fixed(Size::new(PANEL[0], PANEL[1])));
                        });
                });
            }
        });
    }
}

/// The page's room between the toggle and the button after it, past any
/// panel below the toggle.
const GAP: f32 = 400.0;

/// The pop-up panel's least size: the room beside its item.
const PANEL: [f32; 2] = [200.0, 80.0];

struct Window {
    harness: Harness,
    st: StateId<Page>,
    /// Each row as the window's frames last wrote it.
    rows: Arc<Mutex<HashMap<PropId, RowLocal>>>,
}

/// The windows' fonts, built once: Plex Sans with Soft Rubber's glyph sets.
fn fonts() -> Arc<kui_text::FontLibrary> {
    static LIB: OnceLock<Arc<kui_text::FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| {
        Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        ))
    }))
}

impl Window {
    fn new(kind: Kind) -> Self {
        let mut declared = kui_text::DeclaredStyles::new();
        let style = declared.declare(
            &kui_text::TextStyle::default()
                .font_size(14.0)
                .max_lines(1)
                .overflow(kui_text::TextOverflow::Visible),
        );
        let cfg = Config::default().with_text(kui_core::phase::TextConfig::new(fonts(), declared));
        let mut made = None;
        let rows = Arc::new(Mutex::new(HashMap::new()));
        let written = Arc::clone(&rows);
        let tap = move |delta: &FrameDelta| {
            let mut rows = written.lock().expect("the rows");
            rows.extend(delta.rows().iter().map(|write| (write.id, write.row)));
        };
        let root = |cx: &mut kui_app::SetupCx<'_>| {
            let themes = kui_theme_rubber::THEME.install(cx);
            let st = cx.insert_state(|c| Page {
                open: c.local(PopupState::new()),
                presses: c.local(0),
                heard: c.local(None),
                closes: c.local(true),
                other: c.local(PopupState::new()),
            });
            made = Some(st);
            themes.root(PageView { st, style, kind })
        };
        let harness = Harness::tapped_with_root(Env::PANEL, cfg, root, tap);
        let mut window = Self {
            harness,
            st: made.expect("the page"),
            rows,
        };
        window.harness.steps(2);
        window
    }

    fn phases(&self) -> &Phases {
        self.harness.core().phases()
    }

    /// The page's buttons in tree order: the first, the toggle, then the
    /// other.
    fn stops(&self) -> [NodeId; 3] {
        let found = self.pointers(self.phases().root());
        let [first, toggle, other] = found[..] else {
            panic!("three page buttons: {found:?}");
        };
        [first, toggle, other]
    }

    /// The toggle and the button after it ([`Self::stops`]).
    fn buttons(&self) -> (NodeId, NodeId) {
        let [_, toggle, other] = self.stops();
        (toggle, other)
    }

    /// The pointer nodes under `from`, itself included, in tree order.
    fn pointers(&self, from: NodeId) -> Vec<NodeId> {
        let phases = self.phases();
        let mut stack = vec![from];
        let mut found = Vec::new();
        while let Some(node) = stack.pop() {
            if phases
                .nodes()
                .node(node)
                .is_some_and(|entry| entry.flags().contains(NodeFlags::POINTER))
            {
                found.push(node);
            }
            let kids: Vec<_> = phases
                .nodes()
                .children(node)
                .expect("mounted")
                .iter()
                .collect();
            stack.extend(kids.into_iter().rev());
        }
        found
    }

    /// `node`'s middle in the window, for a node in `root`'s panel: its
    /// place in the panel from where the core placed the panel.
    fn middle_in(&self, root: NodeId, node: NodeId) -> (f32, f32) {
        let phases = self.phases();
        let at = phases.popup_placed(root).expect("placed").at;
        let panel = phases
            .nodes()
            .children(root)
            .expect("mounted")
            .first()
            .expect("its panel");
        let [px, py, _, _] = phases.abs_rect(panel).expect("laid out");
        let [x, y, width, height] = phases.abs_rect(node).expect("laid out");
        (at.x + x - px + width / 2.0, at.y + y - py + height / 2.0)
    }

    /// `node`'s middle in the window.
    fn middle(&self, node: NodeId) -> (f32, f32) {
        let [x, y, width, height] = self.phases().abs_rect(node).expect("laid out");
        (x + width / 2.0, y + height / 2.0)
    }

    /// Whether `root`'s panel, its first child where the core placed it,
    /// holds the point.
    fn panel_holds(&self, root: NodeId, (x, y): (f32, f32)) -> bool {
        let phases = self.phases();
        let at = phases.popup_placed(root).expect("placed").at;
        let panel = phases
            .nodes()
            .children(root)
            .expect("mounted")
            .first()
            .expect("its panel");
        let [_, _, width, height] = phases.rect(panel).expect("laid out");
        (at.x..at.x + width).contains(&x) && (at.y..at.y + height).contains(&y)
    }

    fn click(&mut self, node: NodeId) {
        let (x, y) = self.middle(node);
        self.click_at(x, y);
    }

    fn click_at(&mut self, x: f32, y: f32) {
        self.harness.pointer_click(x, y);
        self.harness.steps(1);
    }

    fn key(&mut self, key: NamedKey, modifiers: Modifiers) {
        self.harness.key_named(key, modifiers);
        self.harness.steps(1);
    }

    /// The pop-up roots mounted, fading ones too.
    fn roots(&self) -> Vec<NodeId> {
        self.phases().nodes().roots().iter().skip(1).collect()
    }

    /// How `root`'s placement row last drew its pop-up: its scale and its
    /// opacity.
    fn drawn(&self, root: NodeId) -> (f32, f32) {
        let entry = self.phases().nodes().node(root).expect("mounted");
        let id = entry.rows().get(0).expect("its placement row");
        let row = self.rows.lock().expect("the rows")[&id];
        (row.affine[0][0], row.opacity)
    }

    /// The two rows' generations ([`Kind::Rows`]).
    fn generations(&mut self) -> (u32, u32) {
        let st = self.st;
        self.harness.edit(|lease| {
            let page = lease.state(st).expect("the page");
            (
                page.open.get(lease).generation(),
                page.other.get(lease).generation(),
            )
        })
    }

    fn page(&mut self) -> (PopupState, u32, Option<Reason>) {
        let st = self.st;
        self.harness.edit(|lease| {
            let page = lease.state(st).expect("the page");
            (
                *page.open.get(lease),
                *page.presses.get(lease),
                *page.heard.get(lease),
            )
        })
    }

    fn write(&mut self, write: impl FnOnce(&mut Page, &mut Marks)) {
        let st = self.st;
        self.harness.edit(|lease| lease.update(st, write));
        self.harness.steps(1);
    }

    /// Steps until no pop-up root is left, at most a second's refreshes.
    fn settle(&mut self) {
        for _ in 0..120 {
            if self.roots().is_empty() {
                return;
            }
            self.harness.steps(1);
        }
        panic!("a pop-up root stayed: {:?}", self.roots());
    }
}

/// A press on the page closes a blocking menu, and the page never
/// hears it; a passing popover closes, and the press goes on.
#[test]
fn a_press_on_the_page_closes_a_menu_unheard_and_a_popover_heard() {
    for (kind, presses) in [(Kind::Menu, 0), (Kind::Popover, 1)] {
        let mut w = Window::new(kind);
        let (toggle, other) = w.buttons();
        w.click(toggle);
        assert!(w.page().0.is_open(), "{kind:?}: opened");
        assert_eq!(w.roots().len(), 1, "{kind:?}: its root");
        assert!(
            !w.panel_holds(w.roots()[0], w.middle(other)),
            "{kind:?}: outside it"
        );
        w.click(other);
        let (open, pressed, heard) = w.page();
        assert!(!open.is_open(), "{kind:?}: closed");
        assert_eq!(heard, Some(Reason::OutsidePress), "{kind:?}");
        assert_eq!(pressed, presses, "{kind:?}: the page's press");
        w.settle();
    }
}

/// Key lost to the window's own sheet (a save panel its popover's button
/// opened) closes a menu and keeps a popover; key lost elsewhere closes
/// the popover too. Each hears `Deactivate`.
#[test]
fn key_lost_to_the_windows_own_sheet_keeps_only_a_popover() {
    for (kind, kept) in [(Kind::Menu, false), (Kind::Popover, true)] {
        let mut w = Window::new(kind);
        let (toggle, _) = w.buttons();
        w.click(toggle);
        assert!(w.page().0.is_open(), "{kind:?}: opened");
        w.harness.blur_to(BlurCause::OwnSheet);
        w.harness.steps(1);
        let (open, _, heard) = w.page();
        assert_eq!(open.is_open(), kept, "{kind:?}: its own sheet took key");
        if kept {
            assert_eq!(heard, None, "{kind:?}");
            w.harness.blur();
            w.harness.steps(1);
            assert!(!w.page().0.is_open(), "{kind:?}: key went elsewhere");
        }
        assert_eq!(w.page().2, Some(Reason::Deactivate), "{kind:?}");
        w.settle();
    }
}

/// A press on a menu's panel, beside its item, stays in the panel: the
/// scrim never hears it.
#[test]
fn a_press_on_a_menus_panel_stays_in_it() {
    let mut w = Window::new(Kind::Menu);
    let (toggle, _) = w.buttons();
    w.click(toggle);
    let root = w.roots()[0];
    let at = w.phases().popup_placed(root).expect("placed").at;
    w.click_at(at.x + PANEL[0] - 10.0, at.y + PANEL[1] - 10.0);
    let (open, presses, heard) = w.page();
    assert!(open.is_open(), "still open");
    assert_eq!((presses, heard), (0, None));
}

/// A press beside a sheet lands on its scrim, which swallows it: a sheet
/// has no outside-press rule, so it stays, and the page never hears it.
#[test]
fn a_press_beside_a_sheet_is_swallowed_and_it_stays() {
    let mut w = Window::new(Kind::Sheet);
    let (_, other) = w.buttons();
    w.write(|page, marks| page.open.edit(marks, PopupState::open));
    assert!(
        !w.panel_holds(w.roots()[0], w.middle(other)),
        "beside its panel"
    );
    w.click(other);
    let (open, presses, heard) = w.page();
    assert!(open.is_open());
    assert_eq!((presses, heard), (0, None));
    assert_eq!(w.roots().len(), 1);
}

/// A click on an open popover's anchor toggles it once: the anchor
/// is inside, so the press closes nothing, and its action closes it.
#[test]
fn a_click_on_an_open_popovers_anchor_closes_it_once() {
    let mut w = Window::new(Kind::Popover);
    let (toggle, _) = w.buttons();
    w.click(toggle);
    let opened = w.page().0;
    w.click(toggle);
    let (open, _, heard) = w.page();
    assert!(!open.is_open());
    assert_eq!(open.generation(), opened.generation(), "not opened again");
    assert_eq!(heard, None, "no dismissal: its anchor's action closed it");
    w.settle();
}

/// Escape closes a menu. Its button has the focus back when it had it; a
/// click gives a button none, so after a menu opened by one, with nothing
/// focused before, Space does not open it again.
#[test]
fn escape_closes_a_menu_and_its_button_gets_only_a_focus_it_had() {
    for had in [false, true] {
        let mut w = Window::new(Kind::Menu);
        let (toggle, _) = w.buttons();
        if had {
            w.harness.edit(|lease| lease.focus(Some(toggle)));
            w.harness.steps(1);
        }
        w.click(toggle);
        let root = w.roots()[0];
        let focus = w.phases().focused().expect("a focus");
        assert!(
            w.phases().nodes().ancestors(focus).any(|node| node == root),
            "the focus went into the menu"
        );
        w.key(NamedKey::Escape, Modifiers::NONE);
        assert_eq!(w.page().2, Some(Reason::Cancel));
        w.settle();
        assert_eq!(w.phases().focused(), had.then_some(toggle), "had {had}");
        w.key(NamedKey::Space, Modifiers::NONE);
        assert_eq!(w.page().0.is_open(), had, "Space presses what has it");
    }
}

/// A sheet's cancel only asks. Its owner hears it, and the sheet
/// stays while the owner keeps it open.
#[test]
fn a_sheets_cancel_only_asks() {
    let mut w = Window::new(Kind::Sheet);
    w.write(|page, marks| {
        page.closes.set(marks, false);
        page.open.edit(marks, PopupState::open);
    });
    assert_eq!(w.roots().len(), 1);
    w.key(NamedKey::Escape, Modifiers::NONE);
    let (open, _, heard) = w.page();
    assert_eq!(heard, Some(Reason::Cancel));
    assert!(open.is_open());
    w.harness.steps(4);
    assert_eq!(w.roots().len(), 1, "it stays");
    let stats = w.phases().popups();
    assert_eq!((stats.open, stats.latched), (1, 0));
}

/// A covered window dispatches each input as it comes and runs no frame:
/// a sheet asked to close by Escape takes no Enter until a frame builds its
/// owner's answer, here at its exposure, so a cancel the owner takes never
/// confirms after it; the owner keeps it open, and then Enter confirms.
/// The control: Enter confirms before the cancel.
#[test]
fn a_covered_sheets_cancel_holds_its_enter_until_a_frame() {
    let mut w = Window::new(Kind::SheetEnter);
    w.write(|page, marks| {
        page.closes.set(marks, false);
        page.open.edit(marks, PopupState::open);
    });
    w.key(NamedKey::Enter, Modifiers::NONE);
    assert_eq!(w.page().1, 1, "control: Enter confirms");
    w.harness.send(WindowEvent::Occluded { occluded: true });
    let covered = w.harness.now();
    w.harness.run_until(covered);
    let presents = w.harness.presents();
    w.harness.key_named(NamedKey::Escape, Modifiers::NONE);
    w.harness.run_until(covered + Duration::from_millis(1));
    w.harness.key_named(NamedKey::Enter, Modifiers::NONE);
    w.harness.run_until(covered + Duration::from_millis(2));
    let (open, presses, heard) = w.page();
    assert_eq!(heard, Some(Reason::Cancel), "asked");
    assert_eq!(presses, 1, "no confirm after the cancel");
    assert!(open.is_open());
    assert_eq!(w.harness.presents(), presents, "control: no frame, covered");
    w.harness.send(WindowEvent::Occluded { occluded: false });
    w.harness.steps(2);
    w.key(NamedKey::Enter, Modifiers::NONE);
    assert_eq!(w.page().1, 2, "after a frame, Enter confirms");
}

/// A held Escape asks a sheet's owner once: its repeats ask nothing.
#[test]
fn a_held_escape_asks_a_sheets_owner_once() {
    let mut w = Window::new(Kind::Sheet);
    w.write(|page, marks| {
        page.closes.set(marks, false);
        page.open.edit(marks, PopupState::open);
    });
    let escape = |w: &mut Window, edge| {
        w.harness
            .key(KeyCode::ESCAPE, Modifiers::NONE, edge, Duration::ZERO);
        w.harness.steps(1);
    };
    escape(&mut w, KeyEdge::PRESS);
    assert_eq!(w.page().2, Some(Reason::Cancel));
    w.write(|page, marks| {
        page.heard.set(marks, None);
    });
    for _ in 0..3 {
        escape(&mut w, KeyEdge::REPEAT);
    }
    escape(&mut w, KeyEdge::RELEASE);
    let (open, _, heard) = w.page();
    assert_eq!(heard, None, "a repeat asks nothing");
    assert!(open.is_open());
}

/// Tab in a menu closes it and steps on from its anchor; Shift-Tab steps
/// back from it; Tab with another modifier leaves it open.
#[test]
fn tab_in_a_menu_closes_it_and_steps_on_from_its_anchor() {
    for (modifiers, to) in [(Modifiers::NONE, "next"), (Modifiers::SHIFT, "back")] {
        let mut w = Window::new(Kind::Menu);
        let [first, toggle, other] = w.stops();
        let beside = if to == "next" { other } else { first };
        w.click(toggle);
        w.key(NamedKey::Tab, Modifiers::CONTROL);
        let (open, _, heard) = w.page();
        assert!(open.is_open(), "{to}: Control-Tab leaves it");
        assert_eq!(heard, None, "{to}");
        w.key(NamedKey::Tab, modifiers);
        assert_eq!(w.page().2, Some(Reason::Key), "{to}");
        w.harness.steps(1);
        assert_eq!(
            w.phases().focused(),
            Some(beside),
            "{to}: the stop beside its anchor"
        );
        w.settle();
    }
}

/// Only a pop-up that takes the focus takes the keys with no focus: a list
/// leaves them to the page.
#[test]
fn only_a_pop_up_that_takes_the_focus_takes_the_keys() {
    for (kind, keys) in [
        (Kind::Menu, true),
        (Kind::Popover, true),
        (Kind::List, false),
    ] {
        let mut w = Window::new(kind);
        w.write(|page, marks| page.open.edit(marks, PopupState::open));
        let root = w.roots()[0];
        let flags = w.phases().nodes().node(root).expect("its root").flags();
        assert_eq!(flags.contains(NodeFlags::KEYS), keys, "{kind:?}");
    }
}

/// Closed and opened again in one dispatch, a pop-up is a new
/// generation: it mounts fresh beside the one leaving.
#[test]
fn a_reopen_in_one_dispatch_mounts_fresh_beside_the_one_leaving() {
    let mut w = Window::new(Kind::Popover);
    w.write(|page, marks| page.open.edit(marks, PopupState::open));
    let first = w.roots();
    assert_eq!(first.len(), 1);
    w.write(|page, marks| {
        page.open.edit(marks, |open| {
            open.close();
            open.open();
        });
    });
    let roots = w.roots();
    assert_eq!(roots.len(), 2, "the old one leaving and a fresh one");
    assert!(roots.contains(&first[0]));
    w.write(|page, marks| page.open.edit(marks, PopupState::close));
    w.settle();
}

/// A dismissal that comes late, for an opening closed and opened again
/// before it, leaves the newer opening open: the host sends its own
/// generation, and the owner's reducer drops it.
#[test]
fn a_late_dismissal_leaves_the_newer_opening_open() {
    let mut w = Window::new(Kind::Popover);
    let (_, other) = w.buttons();
    w.write(|page, marks| page.open.edit(marks, PopupState::open));
    let st = w.st;
    // Closed and opened again, and a press on the page, in one dispatch.
    w.harness.edit(|lease| {
        lease.update(st, |page, marks| {
            page.open.edit(marks, |open| {
                open.close();
                open.open();
            });
        });
    });
    let (x, y) = w.middle(other);
    w.harness.pointer_click(x, y);
    w.harness.steps(1);
    let (open, _, heard) = w.page();
    assert_eq!(heard, Some(Reason::OutsidePress), "the first opening's");
    assert_eq!((open.is_open(), open.generation()), (true, 2));
    let stats = w.phases().popups();
    assert_eq!((stats.open, stats.latched), (1, 0));
    w.write(|page, marks| page.open.edit(marks, PopupState::close));
    w.settle();
}

/// One call reached for two rows, each in a plain container, keeps the
/// rows' pop-ups apart by their ids: one opening as the other closes
/// mounts fresh beside it, and both open at one generation are two.
#[test]
fn a_call_reached_for_two_rows_keeps_their_pop_ups_apart() {
    let mut w = Window::new(Kind::Rows);
    w.write(|page, marks| page.open.edit(marks, PopupState::open));
    let first = w.roots();
    assert_eq!(first.len(), 1);
    w.write(|page, marks| {
        page.open.edit(marks, PopupState::close);
        page.other.edit(marks, PopupState::open);
    });
    assert_eq!(w.generations(), (1, 1), "one key but for the rows' ids");
    let roots = w.roots();
    assert_eq!(roots.len(), 2, "the first leaving, the second fresh");
    assert!(roots.contains(&first[0]));
    let stats = w.phases().popups();
    assert_eq!((stats.open, stats.closing), (1, 1));
    w.write(|page, marks| page.other.edit(marks, PopupState::close));
    w.settle();
    w.write(|page, marks| {
        page.open.edit(marks, PopupState::open);
        page.other.edit(marks, PopupState::open);
    });
    assert_eq!(w.generations(), (2, 2));
    assert_eq!(w.roots().len(), 2, "one each");
    assert_eq!(w.phases().popups().open, 2);
    w.write(|page, marks| {
        page.open.edit(marks, PopupState::close);
        page.other.edit(marks, PopupState::close);
    });
    w.settle();
}

/// A picked item's action fires at the pick, while its menu is
/// still leaving.
#[test]
fn a_picked_items_action_fires_at_the_pick() {
    let mut w = Window::new(Kind::Menu);
    let (toggle, _) = w.buttons();
    w.click(toggle);
    let root = w.roots()[0];
    let found = w.pointers(root);
    // Its root (a menu's scrim), its panel and its item.
    let [_, _, item] = found[..] else {
        panic!("its root, its panel and its item: {found:?}");
    };
    let (x, y) = w.middle_in(root, item);
    w.click_at(x, y);
    let (open, presses, heard) = w.page();
    assert_eq!((open.is_open(), presses, heard), (false, 1, None));
    assert_eq!(w.roots(), [root], "its exit has not ended");
    w.settle();
}

/// Reduce Motion from the OS caps a pop-up's motion at Off: the theme's
/// enter plays no frame and its exit none, so the pop-up unmounts at its
/// close, where Full plays both.
#[test]
fn reduce_motion_from_the_os_caps_a_pop_ups_enter() {
    let mut frames = Vec::new();
    for reduce in [false, true] {
        let mut w = Window::new(Kind::List);
        w.harness.system_preferences(reduce, false);
        w.harness.steps(1);
        w.write(|page, marks| page.open.edit(marks, PopupState::open));
        assert_eq!(w.roots().len(), 1);
        frames.push(w.harness.steps(30).frames);
        w.write(|page, marks| page.open.edit(marks, PopupState::close));
        let left = usize::from(!reduce);
        assert_eq!(
            w.roots().len(),
            left,
            "reduce {reduce}: Full fades its exit, Off plays none"
        );
        w.settle();
    }
    assert!(frames[0] > 0, "Full plays the enter: {frames:?}");
    assert_eq!(frames[1], 0, "Off plays no enter: {frames:?}");
}

/// With motion off, a closed pop-up unmounts in the frame of its
/// close.
#[test]
fn with_motion_off_a_closed_pop_up_unmounts_at_once() {
    let mut w = Window::new(Kind::Popover);
    w.harness
        .core_mut()
        .phases_mut()
        .set_motion_mode(MotionMode::Off);
    w.write(|page, marks| page.open.edit(marks, PopupState::open));
    assert_eq!(w.roots().len(), 1);
    w.write(|page, marks| page.open.edit(marks, PopupState::close));
    assert!(w.roots().is_empty());
}

/// Calm keeps a pop-up's fades and drops its scale. The theme's enter only
/// scales, so under Calm the pop-up is drawn at rest from its first frame
/// and its enter plays none; its exit only fades, so it plays as under
/// Full, the pop-up mounted until its end.
#[test]
fn calm_drops_a_pop_ups_scale_and_keeps_its_fade() {
    let (enter, exit) = (RUBBER_POPUP_METRICS.enter, RUBBER_POPUP_METRICS.exit);
    assert!(enter.scale < 1.0 && !enter.fade, "the enter only scales");
    assert!(exit.scale == 1.0 && exit.fade, "the exit only fades");
    for (mode, scales) in [(MotionMode::Full, true), (MotionMode::Calm, false)] {
        let mut w = Window::new(Kind::List);
        w.harness.core_mut().phases_mut().set_motion_mode(mode);
        w.write(|page, marks| page.open.edit(marks, PopupState::open));
        let root = w.roots()[0];
        let (scale, opacity) = w.drawn(root);
        assert_eq!(scale < 1.0, scales, "{mode:?}: first drawn at {scale}");
        assert_eq!(opacity, 1.0, "{mode:?}: no fade in");
        let frames = w.harness.steps(30).frames;
        assert_eq!(frames > 0, scales, "{mode:?}: {frames} enter frames");
        assert_eq!(w.drawn(root), (1.0, 1.0), "{mode:?}: at rest");
        w.write(|page, marks| page.open.edit(marks, PopupState::close));
        let mut fade = vec![1.0];
        while w.roots() == [root] {
            let (scale, opacity) = w.drawn(root);
            assert_eq!(scale, 1.0, "{mode:?}: the exit does not scale");
            fade.push(opacity);
            assert!(fade.len() < 60, "{mode:?}: it never left: {fade:?}");
            w.harness.steps(1);
        }
        assert!(
            fade.len() > 4 && fade.windows(2).all(|pair| pair[1] < pair[0]),
            "{mode:?}: it fades out over its frames: {fade:?}"
        );
    }
}

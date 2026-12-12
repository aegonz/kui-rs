//! Pop-ups declared through `kui_widgets::Ui::popup` in a window: the
//! outside press, the cancel, Tab in a menu, the reopen and the motion
//! mode, each through the harness's input.

use kui_app::testing::{Env, Harness, Modifiers};
use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::input::NamedKey;
use kui_core::layout::Size;
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{Action, ActionCx, Config, Marks, Phases, StateId};
use kui_text::StyleId;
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
    }
}

/// Which pop-up the page declares.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Menu,
    Popover,
    List,
    Sheet,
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

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    style: StyleId,
    kind: Kind,
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st;
        let open = *ui.read(&ui.state(st).open);
        let style = self.style;
        ui.column().show(|ui| {
            let anchor = ui.add(Button::labeled("Open", style, Action::on(st, toggle)));
            // Room under the toggle for its pop-up's panel: the other
            // button is outside it.
            ui.add(Spacer::height(GAP));
            ui.add(Button::labeled("Page", style, Action::on(st, press)));
            let Some(anchor) = anchor else {
                return;
            };
            let on_dismiss = Action::new(st, (), dismissed);
            let anchor = Anchor::node(anchor);
            let popup = match self.kind {
                Kind::Menu => Popup::menu(anchor, on_dismiss),
                Kind::Popover => Popup::popover(anchor, on_dismiss),
                Kind::List => Popup::list(anchor, on_dismiss),
                Kind::Sheet => Popup::sheet(on_dismiss),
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

/// The page's room between its two buttons, past any panel below the
/// toggle.
const GAP: f32 = 400.0;

/// The pop-up panel's least size: the room beside its item.
const PANEL: [f32; 2] = [200.0, 80.0];

struct Window {
    harness: Harness,
    st: StateId<Page>,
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
        let fonts = kui_app::testing::shared_font_library();
        let cfg = Config::default().with_text(kui_core::phase::TextConfig::new(fonts, declared));
        let mut made = None;
        let harness = Harness::with_root(Env::PANEL, cfg, |cx| {
            let themes = kui_theme_rubber::THEME.install(cx);
            let st = cx.insert_state(|c| Page {
                open: c.local(PopupState::new()),
                presses: c.local(0),
                heard: c.local(None),
                closes: c.local(true),
            });
            made = Some(st);
            themes.root(PageView { st, style, kind })
        });
        let mut window = Self {
            harness,
            st: made.expect("the page"),
        };
        window.harness.steps(2);
        window
    }

    fn phases(&self) -> &Phases {
        self.harness.core().phases()
    }

    /// The page's pointer nodes in tree order: the toggle, then the other
    /// button.
    fn buttons(&self) -> (NodeId, NodeId) {
        let found = self.pointers(self.phases().root());
        let [toggle, other] = found[..] else {
            panic!("two page buttons: {found:?}");
        };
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

/// Flow 2: a press on the page closes a blocking menu, and the page never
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
    w.click(other);
    let (open, presses, heard) = w.page();
    assert!(open.is_open());
    assert_eq!((presses, heard), (0, None));
    assert_eq!(w.roots().len(), 1);
}

/// Flow 2: a click on an open popover's anchor toggles it once: the anchor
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

/// Flow 3: Escape closes a menu, and the focus goes back to its anchor.
#[test]
fn escape_closes_a_menu_and_the_focus_returns_to_its_anchor() {
    let mut w = Window::new(Kind::Menu);
    let (toggle, _) = w.buttons();
    w.click(toggle);
    let root = w.roots()[0];
    let focus = w.phases().focused().expect("a focus");
    assert!(
        w.phases().nodes().ancestors(focus).any(|node| node == root),
        "the focus went into the menu"
    );
    w.key(NamedKey::Escape, Modifiers::NONE);
    assert_eq!(w.page().2, Some(Reason::Cancel));
    w.harness.steps(1);
    assert_eq!(w.phases().focused(), Some(toggle), "back to its anchor");
    w.settle();
}

/// Flow 3: a sheet's cancel only asks. Its owner hears it, and the sheet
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

/// Tab in a menu closes it and steps on from its anchor.
#[test]
fn tab_in_a_menu_closes_it_and_steps_on_from_its_anchor() {
    let mut w = Window::new(Kind::Menu);
    let (toggle, other) = w.buttons();
    w.click(toggle);
    w.key(NamedKey::Tab, Modifiers::NONE);
    assert_eq!(w.page().2, Some(Reason::Key));
    w.harness.steps(1);
    assert_eq!(
        w.phases().focused(),
        Some(other),
        "the stop after its anchor"
    );
    w.settle();
}

/// Only a pop-up that takes the focus takes the keys with no focus: a list
/// leaves them to the page.
#[test]
fn only_a_pop_up_that_takes_the_focus_takes_the_keys() {
    for (kind, keys) in [(Kind::Menu, true), (Kind::Sheet, true), (Kind::List, false)] {
        let mut w = Window::new(kind);
        w.write(|page, marks| page.open.edit(marks, PopupState::open));
        let root = w.roots()[0];
        let flags = w.phases().nodes().node(root).expect("its root").flags();
        assert_eq!(flags.contains(NodeFlags::KEYS), keys, "{kind:?}");
    }
}

/// Flow 11: closed and opened again in one dispatch, a pop-up is a new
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

/// Flow 11: a picked item's action fires at the pick, while its menu is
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

/// Flow 11: Reduce Motion from the OS caps a pop-up's motion at Calm: the
/// theme's enter, a scale only, plays no frame, where Full plays it.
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
    }
    assert!(frames[0] > 0, "Full plays the enter: {frames:?}");
    assert_eq!(frames[1], 0, "Calm drops its scale: {frames:?}");
}

/// Flow 11: with motion off, a closed pop-up unmounts in the frame of its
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

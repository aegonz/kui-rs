//! A component's owned state: `Component::OWNS`, `Component::own` and
//! `Ui::own`. Made once before the first view, found by type in the view
//! and in the builders nested in it (a scroll's port among them), freed at
//! the component's unmount, fresh after a remount.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kui_core::cells::{ByPtr, Local};
use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeKind};
use kui_core::overlay::Anchor;
use kui_core::phase::{Action, Body, Config, MeasureCx, Phases, Rd, StateId, lane};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::{
    AppRoot, Component, Dismissed, Lay, OwnCx, Popup, PopupState, Root, ScrollState, Ui, Widget,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 16 << 10,
    segments: 32,
    runs: 64,
    edits: 32,
    ids: 64,
};

kui_core::state! {
    /// What the page shows: a picker for each key.
    struct Page {
        keys: Local<Vec<u64>>,
    }
}

kui_core::state! {
    /// A picker's own state.
    struct Open {
        open: Local<bool>,
    }
}

kui_core::state! {
    /// A picker's second state, of another type.
    struct Hover {
        at: Local<u32>,
    }
}

/// A 10x10 leaf that reports what its nested builder found.
#[derive(PartialEq)]
struct Leaf(bool);

struct LeafBody;

impl Body for LeafBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(10.0, 10.0))
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(1))
    }

    fn make() -> LeafBody {
        LeafBody
    }
}

/// Counts of what the pickers did.
#[derive(Default)]
struct Counts {
    owns: AtomicU64,
    views: AtomicU64,
    /// Views that read `open` true.
    open: AtomicU64,
    /// Each picker's [`Open`], in the order they were made.
    made: Mutex<Vec<StateId<Open>>>,
}

#[derive(PartialEq)]
struct Picker {
    key: u64,
    counts: ByPtr<Arc<Counts>>,
}

impl Component for Picker {
    const OWNS: bool = true;

    fn own(&self, cx: &mut OwnCx<'_>) {
        self.counts.owns.fetch_add(1, Ordering::Relaxed);
        let open = cx
            .state(|s| Open {
                open: s.local(self.key == 2),
            })
            .expect("room");
        self.counts.made.lock().unwrap().push(open);
        cx.state(|s| Hover { at: s.local(0) }).expect("room");
        cx.state(ScrollState::new).expect("room");
    }

    fn view(&self, ui: &mut Ui<'_>) {
        self.counts.views.fetch_add(1, Ordering::Relaxed);
        let open = ui.own::<Open>();
        if *ui.read(&ui.state(open).open) {
            self.counts.open.fetch_add(1, Ordering::Relaxed);
        }
        let scroll = ui.own::<ScrollState>();
        ui.scroll(scroll).show(|ui| {
            // A builder nested in the scroll's port finds them too.
            let hover = ui.own::<Hover>();
            ui.add(Leaf(*ui.read(&ui.state(hover).at) == 0));
        });
    }
}

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    counts: ByPtr<Arc<Counts>>,
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let keys = ui.read(&ui.state(self.st).keys);
        ui.column().show(|ui| {
            for &key in keys {
                ui.add(
                    Picker {
                        key,
                        counts: self.counts.share(),
                    }
                    .key(key),
                );
            }
        });
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Page>,
    counts: Arc<Counts>,
    base: usize,
}

impl Window {
    fn new(keys: Vec<u64>) -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(200, 200, 1.0);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                keys: cx.local(keys),
            });
            (themes, st)
        };
        let counts = Arc::new(Counts::default());
        let phases = unrooted.root(AppRoot::new(
            themes,
            PageView {
                st,
                counts: ByPtr::new(Arc::clone(&counts)),
            },
        ));
        // The window's states, and the one its tooltip host makes as it
        // mounts.
        let base = phases.state_count() + 1;
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
            counts,
            base,
        };
        window.frame();
        window
    }

    fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    fn set_keys(&mut self, keys: Vec<u64>) {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |page, marks| page.keys.set(marks, keys));
        self.frame();
    }

    fn owns(&self) -> u64 {
        self.counts.owns.load(Ordering::Relaxed)
    }

    fn views(&self) -> u64 {
        self.counts.views.load(Ordering::Relaxed)
    }

    fn opened(&self) -> u64 {
        self.counts.open.load(Ordering::Relaxed)
    }

    /// The states the pickers own.
    fn owned_states(&self) -> usize {
        self.phases.state_count() - self.base
    }
}

/// Each picker makes its three states once, before its first view, which
/// finds them by type (the second picker's starts open); the scroll's
/// port, nested in the view, finds them too.
#[test]
fn a_component_owns_its_states_from_its_first_view() {
    let mut window = Window::new(vec![1, 2]);
    assert_eq!((window.owns(), window.views()), (2, 2));
    assert_eq!(window.opened(), 1, "the second picker's own state");
    assert_eq!(window.owned_states(), 6, "three each");
    window.set_keys(vec![1, 2, 3]);
    assert_eq!(window.owns(), 3, "the new picker's alone");
    assert_eq!(window.owned_states(), 9);
}

/// The component's unmount frees its states in the same frame; a remount
/// makes them fresh: the second picker's flag, closed before it left,
/// reads open again, as made.
#[test]
fn an_unmounted_component_frees_its_states() {
    let mut window = Window::new(vec![1, 2]);
    let second = window.counts.made.lock().unwrap()[1];
    window
        .phases
        .lease()
        .update(second, |st, marks| st.open.set(marks, false));
    window.frame();
    assert_eq!((window.views(), window.opened()), (3, 1), "read closed");
    window.set_keys(vec![1]);
    assert_eq!(window.owned_states(), 3, "the gone picker's are freed");
    assert!(window.phases.lease().state(second).is_none());
    window.set_keys(vec![]);
    assert_eq!(window.owned_states(), 0);
    window.set_keys(vec![2]);
    assert_eq!(window.owns(), 3, "a remount makes them again");
    assert_eq!(window.owned_states(), 3);
    assert_eq!(window.opened(), 2, "fresh: open as made");
}

/// A pop-up's content is a tree of its own, and finds the states of the
/// component that declares the pop-up.
#[test]
fn a_pop_ups_content_finds_its_declarers_states() {
    #[derive(PartialEq)]
    struct Opener(ByPtr<Arc<Counts>>);
    impl Component for Opener {
        const OWNS: bool = true;
        fn own(&self, cx: &mut OwnCx<'_>) {
            let open = cx.state(|s| Open {
                open: s.local(true),
            });
            self.0.made.lock().unwrap().extend(open);
        }
        fn view(&self, ui: &mut Ui<'_>) {
            let st = ui.own::<Open>();
            let mut shown = PopupState::new();
            shown.open();
            ui.column().show(|ui| {
                let anchor = Anchor::node(ui.add(Leaf(true)).expect("a mount"));
                let ignored = Action::new(st, (), |_, _, (), _: Dismissed| {});
                ui.popup(&shown, Popup::list(anchor, ignored)).show(|ui| {
                    assert_eq!(self.0.made.lock().unwrap()[..], [ui.own::<Open>()]);
                    self.0.views.fetch_add(1, Ordering::Relaxed);
                    ui.add(Leaf(true));
                });
            });
        }
    }
    // A window root's component owns nothing: the opener is its child.
    #[derive(PartialEq)]
    struct Host(ByPtr<Arc<Counts>>);
    impl Component for Host {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(Opener(self.0.share()));
        }
    }
    let counts = Arc::new(Counts::default());
    let host = Host(ByPtr::new(Arc::clone(&counts)));
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 200, 1.0);
    let themes = kui_widgets::probe::THEME.install(&mut unrooted.lease());
    let mut phases = unrooted.root(AppRoot::new(themes, host));
    phases.frame(true, &mut FrameDelta::with_capacity(DELTA));
    assert_eq!(counts.views.load(Ordering::Relaxed), 1, "the content ran");
}

/// A component without `OWNS` that asks for one stops at its view.
#[test]
#[should_panic(expected = "set Component::OWNS")]
fn ui_own_without_owns_panics() {
    #[derive(PartialEq)]
    struct Plain;
    impl Component for Plain {
        fn view(&self, ui: &mut Ui<'_>) {
            let _ = ui.own::<Open>();
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Root::new(Plain));
    phases.frame(true, &mut FrameDelta::with_capacity(DELTA));
}

/// The core keeps each node's own states: a component its view names finds
/// its own (none), not its parent's.
#[test]
fn a_child_component_does_not_see_its_parents_states() {
    static OUTER_FOUND: AtomicBool = AtomicBool::new(false);
    #[derive(PartialEq)]
    struct Inner;
    impl Component for Inner {
        fn view(&self, ui: &mut Ui<'_>) {
            let _ = ui.own::<Open>();
        }
    }
    #[derive(PartialEq)]
    struct Outer;
    impl Component for Outer {
        const OWNS: bool = true;
        fn own(&self, cx: &mut OwnCx<'_>) {
            cx.state(|s| Open {
                open: s.local(false),
            });
        }
        fn view(&self, ui: &mut Ui<'_>) {
            let _ = ui.own::<Open>();
            OUTER_FOUND.store(true, Ordering::Relaxed);
            ui.add(Inner);
        }
    }
    #[derive(PartialEq)]
    struct Host;
    impl Component for Host {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(Outer);
        }
    }
    let result = std::panic::catch_unwind(|| {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        let themes = kui_widgets::probe::THEME.install(&mut unrooted.lease());
        let mut phases = unrooted.root(AppRoot::new(themes, Host));
        phases.frame(true, &mut FrameDelta::with_capacity(DELTA));
    });
    assert!(
        OUTER_FOUND.load(Ordering::Relaxed),
        "the owner finds its own"
    );
    let message = result.expect_err("Inner asks for a state it does not own");
    let text = message
        .downcast_ref::<String>()
        .map(String::as_str)
        .unwrap_or_default();
    assert!(text.contains("set Component::OWNS"), "{text}");
}

/// A second state of one type at `own` stops a debug build: `Ui::own`
/// could never return it.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "made a second")]
fn a_second_state_of_one_type_stops_a_debug_build() {
    #[derive(PartialEq)]
    struct Twice;
    impl Component for Twice {
        const OWNS: bool = true;
        fn own(&self, cx: &mut OwnCx<'_>) {
            for open in [false, true] {
                cx.state(|s| Open {
                    open: s.local(open),
                });
            }
        }
        fn view(&self, _ui: &mut Ui<'_>) {}
    }
    #[derive(PartialEq)]
    struct Host;
    impl Component for Host {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(Twice);
        }
    }
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = kui_widgets::probe::THEME.install(&mut unrooted.lease());
    let mut phases = unrooted.root(AppRoot::new(themes, Host));
    phases.frame(true, &mut FrameDelta::with_capacity(DELTA));
}

//! [`AppRoot`], the window's root `kui::App` builds (F-422): its first child
//! is the deck, a leaf surface committed tight to the window, and the
//! component's view follows it, laid out loose and stacked at the origin as
//! under a `Root`. A change the view reads costs what it costs under a
//! `Root`, plus one compare at the deck: the deck runs no lane again.

use kui_core::cells::Local;
use kui_core::layout::{Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{BUILD, Config, Phases, StateId};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::{AppRoot, Component, SurfaceBody, Theme, TipHostBody, Ui};

const THEME: Theme = kui_widgets::probe::THEME;

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

kui_core::state! {
    struct Model {
        side: Local<f32>,
    }
}

/// A square of the model's side: one node, smaller than the window.
#[derive(PartialEq)]
struct Square(StateId<Model>);

impl Component for Square {
    fn view(&self, ui: &mut Ui<'_>) {
        let side = *ui.read(&ui.state(self.0).side);
        ui.sized(SizedBox::fixed(Size::new(side, side)))
            .show(|_| {});
    }
}

fn children(phases: &Phases, node: NodeId) -> Vec<NodeId> {
    phases
        .nodes()
        .children(node)
        .map(|c| c.iter().collect())
        .unwrap_or_default()
}

/// A window of 640 x 400 points at `scale` on the probe theme, its root
/// made by `root` from the model and the theme's handle.
fn window<B: kui_core::phase::Body>(
    scale: f32,
    root: impl FnOnce(StateId<Model>, kui_widgets::Themes) -> B,
) -> (Phases, StateId<Model>) {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "scale is 1.0 or 2.0"
    )]
    let (width, height) = ((640.0 * scale) as u32, (400.0 * scale) as u32);
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(width, height, scale);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let st = lease.insert_state(|cx| Model {
            side: cx.local(30.0),
        });
        (st, THEME.install(&mut lease))
    };
    let mut phases = unrooted.root(root(st, themes));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(false, &mut delta);
    (phases, st)
}

/// The visits of one frame after the model's side becomes `side`.
fn resize(phases: &mut Phases, st: StateId<Model>, side: f32) -> Visits {
    phases
        .lease()
        .update(st, |m, marks| m.side.set(marks, side));
    let before = phases.visits();
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(false, &mut delta);
    phases.visits().since(before)
}

#[test]
fn the_deck_fills_the_window_and_the_view_is_laid_out_loose_beside_it() {
    for scale in [1.0_f32, 2.0] {
        let (phases, _) = window(scale, |st, themes| AppRoot::new(themes, Square(st)));
        let root = phases.root();
        let body = phases.body::<AppRoot<Square>>(root).expect("the root");
        assert_ne!(
            body.look(),
            kui_widgets::Look::BARE,
            "the root scope's look"
        );
        let kids = children(&phases, root);
        assert_eq!(
            kids.len(),
            3,
            "scale {scale}: the deck, the view's one node and the tooltip host"
        );
        let deck = kids[0];
        assert!(
            phases.body::<SurfaceBody>(deck).is_some(),
            "the deck is a surface"
        );
        assert!(children(&phases, deck).is_empty(), "the deck is a leaf");
        assert_eq!(
            phases.rect(deck),
            Some([0.0, 0.0, 640.0, 400.0]),
            "scale {scale}: the deck covers the window"
        );
        assert_eq!(
            phases.rect(kids[1]),
            Some([0.0, 0.0, 30.0, 30.0]),
            "scale {scale}: the view's node is loose, at its own size"
        );
        let host = kids[2];
        assert!(
            phases.body::<TipHostBody>(host).is_some(),
            "the window's tooltip host comes last"
        );
        assert!(children(&phases, host).is_empty(), "no tooltip open");
        assert_eq!(
            phases.rect(host),
            Some([0.0, 0.0, 0.0, 0.0]),
            "scale {scale}: the host takes no room"
        );

        // Control: under a `Root` the same view is laid out the same way,
        // with no deck and no tooltip host.
        let (bare, _) = window(scale, |st, themes| themes.root(Square(st)));
        let bare_kids = children(&bare, bare.root());
        assert_eq!(bare_kids.len(), 1);
        assert_eq!(bare.rect(bare_kids[0]), phases.rect(kids[1]));
    }
}

#[test]
fn a_change_the_view_reads_costs_two_compares_more_than_under_a_root() {
    let (mut app, app_st) = window(1.0, |st, themes| AppRoot::new(themes, Square(st)));
    let (mut bare, bare_st) = window(1.0, |st, themes| themes.root(Square(st)));
    for side in [50.0, 20.0, 50.0] {
        let with_deck = resize(&mut app, app_st, side);
        let without = resize(&mut bare, bare_st, side);
        assert_eq!(with_deck.lane(BUILD), 1, "the root's Build re-ran");
        for lane in 0..6 {
            assert_eq!(
                with_deck.lane(lane),
                without.lane(lane),
                "side {side}: lane {lane} runs as often with the deck as without"
            );
        }
        assert_eq!(
            with_deck.compares(),
            without.compares() + 2,
            "side {side}: the deck's and the tooltip host's props are compared once each"
        );
        let kids = children(&app, app.root());
        assert_eq!(app.rect(kids[0]), Some([0.0, 0.0, 640.0, 400.0]));
        assert_eq!(app.rect(kids[1]), Some([0.0, 0.0, side, side]));
    }
}

/// Two top nodes of different sizes.
#[derive(PartialEq)]
struct Pair;

impl Component for Pair {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.sized(SizedBox::fixed(Size::new(30.0, 60.0)))
            .show(|_| {});
        ui.sized(SizedBox::fixed(Size::new(90.0, 20.0)))
            .show(|_| {});
    }
}

#[test]
fn every_top_node_of_the_view_is_loose_at_the_origin_over_the_deck() {
    let (phases, _) = window(1.0, |_, themes| AppRoot::new(themes, Pair));
    let kids = children(&phases, phases.root());
    assert_eq!(
        kids.len(),
        4,
        "the deck, the view's two nodes and the tooltip host"
    );
    assert_eq!(phases.rect(kids[0]), Some([0.0, 0.0, 640.0, 400.0]));
    assert_eq!(phases.rect(kids[1]), Some([0.0, 0.0, 30.0, 60.0]));
    assert_eq!(phases.rect(kids[2]), Some([0.0, 0.0, 90.0, 20.0]));
    assert_eq!(phases.rect(phases.root()), Some([0.0, 0.0, 640.0, 400.0]));
}

//! The pop-up's state and presets, with no window.

use kui_core::anim::Curve;
use kui_core::cells::Local;
use kui_core::phase::{Action, Config, Marks, Phases, StateId};

use super::{Dismiss, Dismissed, Focus, Hits, Motion, Popup, PopupState, TabRule, Tier};
use crate::feel::PopupMetrics;

kui_core::state! {
    struct Menu { open: Local<PopupState> }
}

fn closed(_: &mut Menu, _: &mut Marks) {}

fn state() -> StateId<Menu> {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    lease.insert_state(|cx| Menu {
        open: cx.local(PopupState::new()),
    })
}

const ENTER: Motion = Motion {
    ms: 120,
    curve: Curve::EaseOut,
    scale: 0.97,
    slide: 2.0,
    fade: true,
};

const METRICS: PopupMetrics = PopupMetrics {
    enter: ENTER,
    exit: Motion::fade(80),
    margin: 8.0,
    dim: 0.3,
};

#[test]
fn an_opening_from_closed_is_a_new_generation() {
    let mut state = PopupState::new();
    assert!(!state.is_open());
    state.open();
    state.open();
    assert_eq!((state.is_open(), state.generation()), (true, 1));
    state.toggle();
    assert_eq!((state.is_open(), state.generation()), (false, 1));
    state.toggle();
    assert_eq!((state.is_open(), state.generation()), (true, 2));
}

#[test]
fn a_late_dismissal_leaves_a_newer_opening_open() {
    let mut state = PopupState::new();
    state.open();
    let first = state.generation();
    state.close();
    state.open();
    assert!(!state.dismissed(first), "an earlier opening's");
    assert!(state.is_open());
    assert!(state.dismissed(state.generation()));
    assert!(!state.is_open());
    assert!(!state.dismissed(state.generation()), "closed already");
}

#[test]
fn the_presets_carry_their_kinds_rules() {
    let st = state();
    let on = Action::<Menu, (), Dismissed>::on(st, closed);
    let anchor = super::Anchor::Window(super::Edge::Top);
    let menu = Popup::menu(anchor, on).spec(&METRICS);
    assert_eq!(
        (menu.tier, menu.hits, menu.focus),
        (Tier::Float, Hits::Block, Focus::Into)
    );
    assert!(
        menu.dismiss
            .contains(Dismiss::OUTSIDE_PRESS.with(Dismiss::CANCEL))
    );
    let popover = Popup::popover(anchor, on).spec(&METRICS);
    assert!(popover.dismiss.contains(Dismiss::KEY_ELSEWHERE));
    assert!(!popover.dismiss.contains(Dismiss::DEACTIVATE));
    assert_eq!(popover.place.gap, 4.0, "a popover's gap to its anchor");
    let list = Popup::list(anchor, on).spec(&METRICS);
    assert_eq!((list.hits, list.focus), (Hits::Pass, Focus::Keep));
    for sheet in [Popup::sheet(on), Popup::alert(on)] {
        let spec = sheet.spec(&METRICS);
        assert!(spec.modal && spec.tier == Tier::Modal && spec.dismiss == Dismiss::CANCEL);
        assert_eq!(spec.anchor, super::Anchor::Window(super::Edge::Center));
    }
    let top = super::Anchor::Window(super::Edge::Top);
    assert_eq!(Popup::sheet(on).from_top().spec(&METRICS).anchor, top);
    // Anchored anywhere but the top, so a move to the top shows.
    let low = super::Anchor::Window(super::Edge::BottomRight);
    let popover = Popup::popover(low, on);
    assert_eq!(popover.from_top().spec(&METRICS).anchor, low, "not modal");
    let tooltip = Popup::tooltip(anchor, on);
    assert!(!tooltip.pressed());
    assert_eq!(tooltip.spec(&METRICS).focus, Focus::Keep);
    let toasts = Popup::toasts(super::Edge::BottomRight, on);
    assert!(!toasts.pressed());
    let toasts = toasts.spec(&METRICS);
    assert_eq!((toasts.tier, toasts.dismiss), (Tier::Notice, Dismiss::NONE));
    assert_eq!(Popup::menu(anchor, on).tab(), TabRule::Step);
    assert_eq!(Popup::popover(anchor, on).tab(), TabRule::Pass);
    let handed = Popup::menu(anchor, on).tab_hands_back();
    assert_eq!(handed.tab(), TabRule::HandBack);
    assert_eq!(
        handed.on_enter((), true).tab(),
        TabRule::HandBack,
        "kept past on_enter"
    );
}

#[test]
fn the_feel_gives_the_motions_and_the_margin_and_the_opaque_kinds_no_enter_fade() {
    let st = state();
    let on = Action::<Menu, (), Dismissed>::on(st, closed);
    let anchor = super::Anchor::Window(super::Edge::Top);
    for opaque in [
        Popup::menu(anchor, on),
        Popup::list(anchor, on),
        Popup::tooltip(anchor, on),
    ] {
        let spec = opaque.spec(&METRICS);
        assert_eq!(
            spec.enter,
            Motion {
                fade: false,
                ..ENTER
            }
        );
        assert_eq!((spec.exit, spec.place.margin), (METRICS.exit, 8.0));
    }
    for faded in [
        Popup::popover(anchor, on),
        Popup::sheet(on),
        Popup::toasts(super::Edge::Top, on),
    ] {
        let spec = faded.spec(&METRICS);
        assert_eq!(
            (spec.enter, spec.exit, spec.place.margin),
            (ENTER, METRICS.exit, 8.0)
        );
    }
}

#[test]
fn a_modal_kind_takes_the_feels_dim_and_the_others_none() {
    let st = state();
    let on = Action::<Menu, (), Dismissed>::on(st, closed);
    let anchor = super::Anchor::Window(super::Edge::Top);
    for modal in [Popup::sheet(on), Popup::alert(on)] {
        assert_eq!(modal.spec(&METRICS).dim.to_bits(), METRICS.dim.to_bits());
    }
    for other in [
        Popup::menu(anchor, on),
        Popup::popover(anchor, on),
        Popup::list(anchor, on),
        Popup::tooltip(anchor, on),
        Popup::toasts(super::Edge::Top, on),
    ] {
        assert_eq!(other.spec(&METRICS).dim.to_bits(), 0.0_f32.to_bits());
    }
}

/// A clone is the same pop-up: an alert is answered by a cancel, a menu
/// hands Tab back, and both keep their place and their press.
#[test]
fn a_clone_is_the_same_pop_up() {
    let st = state();
    let on = Action::<Menu, (), Dismissed>::on(st, closed);
    let anchor = super::Anchor::Window(super::Edge::Top);
    for popup in [Popup::alert(on), Popup::menu(anchor, on).tab_hands_back()] {
        let clone = popup.clone();
        assert_eq!(clone.answers(), popup.answers());
        assert_eq!(clone.tab(), popup.tab());
        assert_eq!(clone.pressed(), popup.pressed());
        assert_eq!(clone.spec(&METRICS), popup.spec(&METRICS));
    }
}

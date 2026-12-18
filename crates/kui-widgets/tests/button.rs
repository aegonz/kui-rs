//! The key button on a themed window, headless: what activates it (two
//! clicks in one batch, Enter, Space; not a drag-out, a cancel, another
//! button, a key with a modifier, a repeat, a press held across a
//! disable, a focus move or a disabled key), the focus ring's rule, the
//! cursor, the lanes a hover and a press re-run, the root's look, its
//! reserve, its records under Soft Rubber as drawn today (flat faces, no
//! inner shadows), its pixels rasterized by kui-oracle at three scales,
//! and incremental equals fresh for the root look in every state.

mod common;

use common::{
    Contents, Spec, Window, click, down, down_with, flags, key, key_with, leave, move_to, tab,
    take_cursor, up, up_with,
};
use kui_core::input::{
    Button as Pointer, CursorIcon, Event, Handled, Input, Key, Modifiers, NamedKey, Point, Stamp,
};
use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, NodeKind, RecordReserve};
use kui_core::phase::{BUILD, MEASURE, PAINT};
use kui_core::slots::At;
use kui_records::{KindId, Paint, QuadRec, QuadVariant, RowIndex, flags as rec};
use kui_types::Color;
use kui_widgets::theme::{CHROME_TOKENS, Srgb};
use kui_widgets::{
    Button, Component, Finish, Interaction, Look, Part, Root, State, Theme, Themes, Token, Ui,
};

const THEME: Theme = kui_widgets::probe::THEME;

/// A key's records at full fidelity under `probe::FEEL`, by state: outer
/// shadows, face, and inner shadows, plus the ring when it shows.
fn flat_count(finish: Finish, state: State) -> usize {
    match (finish, state) {
        (_, State::Disabled | State::Blocked) => 2,
        (Finish::Primary, State::Pressed | State::Selected) => 2,
        (_, State::Pressed | State::Selected) => 2,
        _ => 3,
    }
}

/// The root's look.
fn look(w: &Window) -> Look {
    w.phases
        .body::<Root<common::Screen>>(w.phases.root())
        .expect("the root")
        .look()
}

/// `token`'s value under the theme.
fn srgb(token: Token) -> Srgb {
    let scheme = THEME.scheme();
    scheme
        .value(token)
        .unwrap_or_else(|| THEME.palette().block(&scheme)[token as usize - CHROME_TOKENS])
}

/// Two pixels within `tolerance` per channel.
fn near(a: [u8; 4], b: [u8; 3], tolerance: u8) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= tolerance)
}

/// Whether a quad names a literal colour.
fn literal(quad: &QuadRec) -> bool {
    quad.flags() & (rec::LIT0 | rec::LIT1 | rec::QUAD_AUX_LITERAL) != 0
}

#[test]
fn two_clicks_in_one_batch_fire_twice() {
    let mut w = Window::new(&THEME, &[Spec::new(7)], &[], 2.0);
    let key = w.keys()[0];
    let at = w.at(key, 0.5, 0.5);
    let [d, u] = click(at);
    w.send(&[move_to(at), d, u, d, u]);
    assert_eq!(w.clicks(), [7, 7]);
}

/// An up outside, after a drag-out, does not fire; nor does an up inside
/// after the pointer left and came back (the drag-out let the press go);
/// nor one after a cancel.
#[test]
fn a_drag_out_or_a_cancel_lets_the_press_go() {
    let mut w = Window::new(&THEME, &[Spec::new(0)], &[], 2.0);
    let k = w.keys()[0];
    let (inside, outside) = (w.at(k, 0.5, 0.5), w.at(k, 0.5, 1.5));
    w.send(&[move_to(inside), down(inside)]);
    assert_eq!(w.state(k, true), State::Pressed);
    w.send(&[move_to(outside)]);
    assert_eq!(w.state(k, true), State::Idle, "dragged out");
    w.send(&[up(outside)]);
    // Out and back in, each its own batch (a batch coalesces moves).
    w.send(&[move_to(inside), down(inside)]);
    w.send(&[move_to(outside)]);
    w.send(&[move_to(inside)]);
    assert_eq!(w.state(k, true), State::Hover, "back over it, not pressed");
    w.send(&[up(inside)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.send(&[
        down(inside),
        Input::Cancel {
            stamp: Stamp::at(std::time::Instant::now()),
        },
    ]);
    assert_eq!(w.state(k, true), State::Hover, "the cancel let it go");
    w.send(&[up(inside)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    // The control: a plain click fires.
    w.send(&click(inside));
    assert_eq!(w.clicks(), [0]);
}

/// Tab skips a disabled key; Enter fires on its down and not on a repeat;
/// Space presses on its down and fires on its up.
#[test]
fn enter_and_space_activate_the_focused_key() {
    let keys = [Spec::new(0), Spec::new(1).enabled(false), Spec::new(2)];
    let mut w = Window::new(&THEME, &keys, &[], 2.0);
    let k = w.keys();
    assert!(!flags(&w, k[1]).contains(NodeFlags::FOCUSABLE));
    w.send(&tab());
    assert_eq!(w.phases.focused(), Some(k[0]));
    w.send(&tab());
    assert_eq!(
        w.phases.focused(),
        Some(k[2]),
        "the disabled key is skipped"
    );
    w.send(&[key(NamedKey::Enter, true, false)]);
    w.send(&[
        key(NamedKey::Enter, true, true),
        key(NamedKey::Enter, false, false),
    ]);
    assert_eq!(w.clicks(), [2]);
    w.send(&[key(NamedKey::Space, true, false)]);
    assert_eq!(w.state(k[2], true), State::Pressed);
    assert_eq!(w.clicks(), [2], "Space fires on its up");
    w.send(&[key(NamedKey::Space, false, false)]);
    assert_eq!(w.clicks(), [2, 2]);
    assert_eq!(w.state(k[2], true), State::Idle);
}

/// A key with a modifier held is the app's shortcut, not the button's:
/// Cmd+Enter, Shift+Enter and Ctrl+Space neither fire nor press. A
/// modifier pressed while Space is held still lets its up fire (its down
/// was bare). The control: a bare Enter fires.
#[test]
fn a_key_with_a_modifier_is_left_to_the_app() {
    let mut w = Window::new(&THEME, &[Spec::new(0)], &[], 2.0);
    let k = w.keys()[0];
    w.send(&tab());
    assert_eq!(w.phases.focused(), Some(k));
    for modifiers in [Modifiers::SUPER, Modifiers::SHIFT] {
        w.send(&[
            key_with(NamedKey::Enter, true, false, modifiers),
            key_with(NamedKey::Enter, false, false, modifiers),
        ]);
    }
    w.send(&[key_with(NamedKey::Space, true, false, Modifiers::CONTROL)]);
    assert_eq!(w.state(k, true), State::Idle, "Ctrl+Space presses nothing");
    w.send(&[key_with(NamedKey::Space, false, false, Modifiers::CONTROL)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.send(&[key(NamedKey::Space, true, false)]);
    assert_eq!(w.state(k, true), State::Pressed);
    w.send(&[key_with(NamedKey::Space, false, false, Modifiers::SHIFT)]);
    assert_eq!(w.clicks(), [0], "held bare, it fires with Shift down");
    w.send(&[key(NamedKey::Enter, true, false)]);
    assert_eq!(w.clicks(), [0, 0], "the control: a bare Enter fires");
}

/// A Space repeat that finds the key unarmed arms nothing, so its up does
/// not fire; a repeat while held keeps the press.
#[test]
fn a_space_repeat_arms_nothing() {
    let mut w = Window::new(&THEME, &[Spec::new(0)], &[], 2.0);
    let k = w.keys()[0];
    w.send(&tab());
    w.send(&[key(NamedKey::Space, true, true)]);
    assert_eq!(w.state(k, true), State::Idle, "a repeat alone");
    w.send(&[key(NamedKey::Space, false, false)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.send(&[key(NamedKey::Space, true, false)]);
    w.send(&[key(NamedKey::Space, true, true)]);
    assert_eq!(w.state(k, true), State::Pressed, "held, then repeated");
    w.send(&[key(NamedKey::Space, false, false)]);
    assert_eq!(w.clicks(), [0], "the control: held, it fires");
}

/// Space held while Tab moves the focus lets the press go: neither key
/// fires on its up.
#[test]
fn space_held_while_the_focus_moves_fires_nothing() {
    let mut w = Window::new(&THEME, &[Spec::new(0), Spec::new(1)], &[], 2.0);
    let k = w.keys();
    w.send(&tab());
    w.send(&[key(NamedKey::Space, true, false)]);
    assert_eq!(w.state(k[0], true), State::Pressed);
    w.send(&tab());
    assert_eq!(w.phases.focused(), Some(k[1]));
    assert_eq!(w.state(k[0], true), State::Idle, "the focus took the press");
    w.send(&[key(NamedKey::Space, false, false)]);
    assert_eq!(w.state(k[1], true), State::Idle);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.send(&[key(NamedKey::Space, true, false)]);
    w.send(&[key(NamedKey::Space, false, false)]);
    assert_eq!(w.clicks(), [1], "the control: a whole Space fires");
}

/// The interaction rules alone, event by event: a cancel and a focus loss
/// let a held Space go, each saying the look changed, and the up after
/// either activates nothing.
#[test]
fn a_cancel_or_a_focus_loss_lets_space_go() {
    let size = Size::new(10.0, 10.0);
    let space = |pressed| Event::Key {
        key: Key::Named(NamedKey::Space),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: "",
        command: None,
    };
    for letting_go in [Event::Cancel, Event::FocusLost] {
        let mut i = Interaction::default();
        assert!(i.event(&space(true), true, size).changed);
        assert_eq!(i.state(true), State::Pressed);
        let out = i.event(&letting_go, true, size);
        assert!(out.changed, "{letting_go:?}");
        assert_eq!(i.state(true), State::Idle, "{letting_go:?}");
        assert!(
            !i.event(&space(false), true, size).activate,
            "{letting_go:?}"
        );
    }
    let mut i = Interaction::default();
    let _ = i.event(&space(true), true, size);
    assert!(
        i.event(&space(false), true, size).activate,
        "the control: Space down and up activates"
    );
}

/// The keys the key leaves to the app, event by event: Cmd+Enter,
/// Shift+Enter, Ctrl+Space (down and up) and a Space repeat that finds it
/// unarmed are not handled, so they go on to a `KEYS` ancestor. The
/// control: a bare Enter, and a repeat of a held Space, are handled.
#[test]
fn a_modified_key_or_an_unarmed_repeat_goes_on_up() {
    let size = Size::new(10.0, 10.0);
    let stroke = |named, pressed, repeat, modifiers| Event::Key {
        key: Key::Named(named),
        pressed,
        repeat,
        modifiers,
        text: "",
        command: None,
    };
    let left = [
        stroke(NamedKey::Enter, true, false, Modifiers::SUPER),
        stroke(NamedKey::Enter, true, false, Modifiers::SHIFT),
        stroke(NamedKey::Space, true, false, Modifiers::CONTROL),
        stroke(NamedKey::Space, false, false, Modifiers::CONTROL),
        stroke(NamedKey::Space, true, true, Modifiers::NONE),
    ];
    let mut i = Interaction::default();
    for event in &left {
        let out = i.event(event, true, size);
        assert_eq!(out.handled, Handled::No, "{event:?}");
        assert!(!out.activate && !out.changed, "{event:?}");
        assert_eq!(i.state(true), State::Idle, "{event:?}");
    }
    let enter = stroke(NamedKey::Enter, true, false, Modifiers::NONE);
    let out = i.event(&enter, true, size);
    assert!(
        out.handled == Handled::Yes && out.activate,
        "the control: {out:?}"
    );
    let _ = i.event(
        &stroke(NamedKey::Space, true, false, Modifiers::NONE),
        true,
        size,
    );
    let repeat = stroke(NamedKey::Space, true, true, Modifiers::NONE);
    assert_eq!(
        i.event(&repeat, true, size).handled,
        Handled::Yes,
        "the control: a held Space's repeat"
    );
}

/// A key takes its primary press, so a clickable ancestor gets none of
/// it. Disabled: the down, a drag's start, a long press, the up and the
/// click, each handled with no press, capture or activation. Enabled: the
/// click, a drag's start and a long press, none of which activates (the
/// up does). The control: another button goes on up, enabled or not.
#[test]
fn a_key_keeps_its_press_from_its_ancestors() {
    let size = Size::new(10.0, 10.0);
    let at = Point::new(5.0, 5.0);
    let (primary, modifiers) = (Pointer::Primary, Modifiers::NONE);
    let click = Event::Click {
        button: primary,
        at,
        count: 1,
        modifiers,
    };
    let press = [
        Event::Down {
            button: primary,
            at,
            modifiers,
        },
        Event::DragStart {
            button: primary,
            from: at,
            at,
        },
        Event::LongPress {
            button: primary,
            at,
        },
        Event::Up {
            button: primary,
            at,
            modifiers,
        },
        click,
    ];
    let mut i = Interaction::default();
    for event in &press {
        let out = i.event(event, false, size);
        assert_eq!(out.handled, Handled::Yes, "{event:?}");
        assert!(!out.capture && !out.activate, "{event:?}");
        assert_eq!(i.state(false), State::Disabled, "{event:?}");
    }
    let secondary = Event::Down {
        button: Pointer::Secondary,
        at,
        modifiers,
    };
    let mut on = Interaction::default();
    for event in [&press[1], &press[2], &click] {
        let out = on.event(event, true, size);
        assert_eq!(out.handled, Handled::Yes, "enabled: {event:?}");
        assert!(!out.capture && !out.activate, "enabled: {event:?}");
        assert_eq!(on.state(true), State::Idle, "enabled: {event:?}");
    }
    let other = Event::Click {
        button: Pointer::Secondary,
        at,
        count: 1,
        modifiers,
    };
    for enabled in [true, false] {
        let mut i = Interaction::default();
        assert_eq!(i.event(&secondary, enabled, size).handled, Handled::No);
        assert_eq!(
            i.event(&other, enabled, size).handled,
            Handled::No,
            "the control: another button's click goes on up ({enabled})"
        );
    }
}

/// A disabled key takes only the up that ends a down it took: an up with
/// no down, or after the pointer left or a cancel, goes on up to whoever
/// took its down. Enabled again before the up, it still takes that up and
/// activates nothing.
#[test]
fn a_disabled_key_takes_only_the_up_of_its_own_down() {
    let size = Size::new(10.0, 10.0);
    let at = Point::new(5.0, 5.0);
    let modifiers = Modifiers::NONE;
    let down = Event::Down {
        button: Pointer::Primary,
        at,
        modifiers,
    };
    let up = Event::Up {
        button: Pointer::Primary,
        at,
        modifiers,
    };
    let mut i = Interaction::default();
    assert_eq!(i.event(&up, false, size).handled, Handled::No, "no down");
    for between in [Event::Leave, Event::Cancel] {
        let _ = i.event(&down, false, size);
        let _ = i.event(&between, false, size);
        let out = i.event(&up, false, size);
        assert_eq!(out.handled, Handled::No, "{between:?}");
    }
    let _ = i.event(&down, false, size);
    let out = i.event(&up, true, size);
    assert_eq!(out.handled, Handled::Yes, "enabled before its up");
    assert!(!out.activate, "enabled before its up");
    let _ = i.event(&down, false, size);
    assert_eq!(
        i.event(&up, false, size).handled,
        Handled::Yes,
        "the control: the up of its own down"
    );
}

/// Another button neither presses nor fires; the control: the primary
/// does.
#[test]
fn another_button_neither_presses_nor_fires() {
    let mut w = Window::new(&THEME, &[Spec::new(0)], &[], 2.0);
    let k = w.keys()[0];
    let at = w.at(k, 0.5, 0.5);
    w.send(&[move_to(at)]);
    for button in [Pointer::Secondary, Pointer::Middle] {
        w.send(&[down_with(at, button)]);
        assert_eq!(w.state(k, true), State::Hover, "{button:?}");
        w.send(&[up_with(at, button)]);
    }
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.send(&click(at));
    assert_eq!(w.clicks(), [0], "the control");
}

/// A press held across a disable and an enable, a frame each, is let go:
/// the key shows its hover, and the up activates nothing. The control: a
/// press that stays enabled fires.
#[test]
fn a_press_held_across_a_disable_does_not_fire() {
    let mut w = Window::new(&THEME, &[Spec::new(0)], &[], 2.0);
    let k = w.keys()[0];
    let at = w.at(k, 0.5, 0.5);
    w.send(&[move_to(at), down(at)]);
    assert_eq!(w.state(k, true), State::Pressed);
    w.set_keys(&[Spec::new(0).enabled(false)]);
    w.set_keys(&[Spec::new(0)]);
    assert_eq!(w.state(k, true), State::Hover, "let go while disabled");
    w.send(&[up(at)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.send(&[down(at)]);
    w.set_keys(&[Spec::new(0)]);
    w.send(&[up(at)]);
    assert_eq!(w.clicks(), [0], "the control: no disable between");
}

/// A key under a root that was given no look stops at its first Paint,
/// saying how to give one.
#[test]
#[should_panic(expected = "install one with `Theme::install`")]
fn a_key_with_no_theme_says_how_to_install_one() {
    let _ = Window::bare(&THEME, &[Spec::new(0)]);
}

/// A component the window's root does not show.
#[derive(PartialEq)]
struct Elsewhere;

impl Component for Elsewhere {
    fn view(&self, _ui: &mut Ui<'_>) {}
}

/// `Root::set_look` names the root's component: another type is refused.
/// The same look again rebuilds nothing; a new one rebuilds the root's
/// view.
#[test]
fn setting_the_roots_look_rebuilds_only_on_a_change() {
    let mut w = Window::new(&THEME, &[Spec::new(0)], &[], 2.0);
    let before = look(&w);
    assert!(!Root::<Elsewhere>::set_look(&mut w.phases.lease(), before));
    assert!(Root::<common::Screen>::set_look(
        &mut w.phases.lease(),
        before
    ));
    assert_eq!(w.frame().lane(BUILD), 0, "the same look");
    let again = {
        let mut lease = w.phases.lease();
        let themes = Themes::of_window(&lease).expect("installed");
        let again = themes.add_scope(&mut lease, None);
        assert!(Root::<common::Screen>::set_look(&mut lease, again));
        again
    };
    assert_ne!(again, before, "a new scope is a new look");
    assert!(
        w.frame().lane(BUILD) >= 1,
        "the control: a new look rebuilds"
    );
    assert_eq!(look(&w), again);
}

/// An overlay's root, another table root, takes the window's look with
/// `Root::with_look`, and `set_look_of` gives it a new one (rebuilding
/// its view only on a change); a node that is not a `Root<C>` takes none.
#[test]
fn an_overlay_root_takes_a_look() {
    let mut w = Window::new(&THEME, &[Spec::new(0)], &[], 1.0);
    let before = look(&w);
    let overlay = {
        let mut lease = w.phases.lease();
        let spec = MountSpec {
            flags: NodeFlags::OVERLAY,
            ..MountSpec::new(NodeKind::new(0))
        };
        lease
            .mount(None, At::End, spec, Root::with_look(Menu, before))
            .expect("a table root")
    };
    w.frame();
    let menu_key = w
        .phases
        .nodes()
        .children(overlay)
        .expect("mounted")
        .iter()
        .next();
    let menu_key = menu_key.expect("the menu's key");
    assert_eq!(
        w.quads(menu_key).len(),
        flat_count(Finish::Neutral, State::Idle)
    );
    assert!(Root::<Menu>::set_look_of(
        &mut w.phases.lease(),
        overlay,
        before
    ));
    assert_eq!(w.frame().lane(BUILD), 0, "the same look");
    let again = {
        let mut lease = w.phases.lease();
        let themes = Themes::of_window(&lease).expect("installed");
        themes.add_scope(&mut lease, None)
    };
    assert!(Root::<Menu>::set_look_of(
        &mut w.phases.lease(),
        overlay,
        again
    ));
    assert_eq!(
        w.frame().lane(BUILD),
        1,
        "the control: a new look rebuilds the menu alone"
    );
    let body = w.phases.body::<Root<Menu>>(overlay).expect("the menu");
    assert_eq!(body.look(), again);
    assert!(!Root::<Menu>::set_look_of(
        &mut w.phases.lease(),
        menu_key,
        again
    ));
    let root = w.phases.root();
    assert!(!Root::<Menu>::set_look_of(
        &mut w.phases.lease(),
        root,
        again
    ));
}

/// An overlay's view: one key.
#[derive(PartialEq)]
struct Menu;

impl Component for Menu {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(Button::new(()));
    }
}

/// The ring shows for keyboard focus only: clicking a button leaves focus
/// untouched (only a `CLICK_FOCUS` node takes it on a click), Tab focuses
/// each button with the ring, and a pointer down on the focused button
/// clears its ring. The program's focus follows the core's advice
/// (`visible`), never the cause: no ring after a click, the ring after a
/// key press.
#[test]
fn the_ring_follows_keyboard_focus() {
    let keys = [Spec::new(0), Spec::new(1)];
    let mut w = Window::new(&THEME, &keys, &[], 2.0);
    let k = w.keys();
    let (a, b) = (w.at(k[0], 0.5, 0.5), w.at(k[1], 0.5, 0.5));
    w.send(&click(a));
    assert_eq!(
        w.phases.focused(),
        None,
        "clicking a button leaves focus where it was"
    );
    assert!(!w.interaction(k[0]).ring(true), "with no ring");
    assert_eq!(
        w.quads(k[0]).len(),
        flat_count(Finish::Neutral, State::Hover)
    );
    w.send(&tab());
    assert_eq!(w.phases.focused(), Some(k[0]));
    assert!(w.interaction(k[0]).ring(true));
    w.send(&tab());
    assert_eq!(w.phases.focused(), Some(k[1]));
    assert!(w.interaction(k[1]).ring(true));
    assert_eq!(
        w.quads(k[1]).len(),
        flat_count(Finish::Neutral, State::Idle) + 1,
        "the ring"
    );
    w.send(&[move_to(b), down(b)]);
    assert!(!w.interaction(k[1]).ring(true), "a pointer down clears it");
    assert_eq!(
        w.quads(k[1]).len(),
        flat_count(Finish::Neutral, State::Pressed)
    );
    w.send(&[up(b)]);
    assert_eq!(w.clicks(), [0, 1]);
    w.phases.lease().focus(Some(k[0]));
    w.frame();
    assert_eq!(w.phases.focused(), Some(k[0]), "the program's focus");
    assert!(!w.interaction(k[0]).ring(true), "after a click: no ring");
    // An arrow the keys do not take: the last input that tells is a key.
    w.send(&[
        key(NamedKey::ArrowDown, true, false),
        key(NamedKey::ArrowDown, false, false),
    ]);
    w.phases.lease().focus(Some(k[1]));
    w.frame();
    assert_eq!(w.phases.focused(), Some(k[1]));
    assert!(
        w.interaction(k[1]).ring(true),
        "after a key press: the ring"
    );
    w.frame();
    assert_eq!(
        w.quads(k[1]).len(),
        flat_count(Finish::Neutral, State::Hover) + 1,
        "drawn"
    );
}

/// A disabled key draws the interlock, never fires and never presses;
/// disabling a held key lets its press go, so its up does not fire.
#[test]
fn a_disabled_key_never_fires() {
    let mut w = Window::new(&THEME, &[Spec::new(0).enabled(false)], &[], 2.0);
    let k = w.keys()[0];
    let at = w.at(k, 0.5, 0.5);
    w.send(&[move_to(at), down(at)]);
    assert_eq!(w.state(k, false), State::Disabled);
    assert_eq!(
        w.quads(k).len(),
        flat_count(Finish::Neutral, State::Disabled)
    );
    w.send(&[up(at), key(NamedKey::Enter, true, false)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.set_keys(&[Spec::new(0)]);
    w.send(&[down(at)]);
    assert_eq!(w.state(k, true), State::Pressed);
    w.set_keys(&[Spec::new(0).enabled(false)]);
    w.send(&[move_to(at), up(at)]);
    assert_eq!(w.clicks(), Vec::<u32>::new(), "disabled mid-press");
    w.set_keys(&[Spec::new(0)]);
    w.send(&click(at));
    assert_eq!(w.clicks(), [0], "the control: enabled again, it fires");
}

/// A hover and a press each re-run the key's Paint alone; a click's
/// write, which no view reads, re-runs nothing else. The control: a
/// finish change rebuilds the screen and repaints the key.
#[test]
fn hover_and_press_repaint_the_key_alone() {
    let mut w = Window::new(&THEME, &[Spec::new(0), Spec::new(1)], &[], 2.0);
    let k = w.keys()[0];
    let at = w.at(k, 0.5, 0.5);
    let lanes = |v: kui_core::visits::Visits| [v.lane(BUILD), v.lane(MEASURE), v.lane(PAINT)];
    assert_eq!(lanes(w.send(&[move_to(at)])), [0, 0, 1], "hover");
    assert_eq!(lanes(w.send(&[down(at)])), [0, 0, 1], "press");
    assert_eq!(lanes(w.send(&[up(at)])), [0, 0, 1], "release and click");
    assert_eq!(lanes(w.send(&[move_to(at)])), [0, 0, 0], "nothing changed");
    assert_eq!(w.clicks(), [0]);
    let visits = w.set_keys(&[Spec::new(0).finish(Finish::Primary), Spec::new(1)]);
    assert_eq!(visits.lane(BUILD), 1, "the screen's Build: the control");
    assert_eq!(visits.lane(PAINT), 1, "the rebound key");
}

/// The cursor is the pointer over an enabled key and `not-allowed` over a
/// disabled one, asked again when a hovered key is rebound.
#[test]
fn the_cursor_says_whether_a_key_takes_the_click() {
    let keys = [Spec::new(0), Spec::new(1).enabled(false)];
    let mut w = Window::new(&THEME, &keys, &[], 2.0);
    let k = w.keys();
    let _ = take_cursor(&mut w);
    w.send(&[move_to(w.at(k[0], 0.5, 0.5))]);
    assert_eq!(take_cursor(&mut w), Some(CursorIcon::Pointer));
    w.send(&[move_to(w.at(k[1], 0.5, 0.5))]);
    assert_eq!(take_cursor(&mut w), Some(CursorIcon::NotAllowed));
    w.send(&[move_to(Point::new(2.0, 2.0))]);
    assert_eq!(take_cursor(&mut w), Some(CursorIcon::Default));
    w.send(&[move_to(w.at(k[0], 0.5, 0.5))]);
    assert_eq!(take_cursor(&mut w), Some(CursorIcon::Pointer));
    w.set_keys(&[Spec::new(0).enabled(false), Spec::new(1).enabled(false)]);
    assert_eq!(
        take_cursor(&mut w),
        Some(CursorIcon::NotAllowed),
        "asked again"
    );
}

/// Every key reserves its part's cap and the ring's, whatever its finish
/// or state, and draws within it: a state or finish change never grows a
/// buffer.
#[test]
fn the_reserve_is_the_largest_list_not_a_sum() {
    let reserve =
        RecordReserve::NONE.records(KindId::Quad, Part::KEY.cap() + Part::FOCUS_RING.cap());
    assert_eq!(
        Part::KEY.cap() + Part::FOCUS_RING.cap(),
        6,
        "five layers and the ring"
    );
    let keys = [
        Spec::new(0),
        Spec::new(1).finish(Finish::Primary),
        Spec::new(2).enabled(false),
    ];
    let mut w = Window::new(&THEME, &keys, &[], 2.0);
    let k = w.keys();
    let reserves = |w: &Window| -> Vec<RecordReserve> {
        k.iter()
            .map(|&n| w.phases.nodes().node(n).expect("mounted").reserve())
            .collect()
    };
    assert_eq!(reserves(&w), [reserve; 3]);
    w.set_keys(&[
        Spec::new(0).finish(Finish::Negative),
        Spec::new(1),
        Spec::new(2).finish(Finish::Primary),
    ]);
    assert_eq!(w.keys(), k, "rebound, not remounted");
    assert_eq!(reserves(&w), [reserve; 3]);
    w.send(&tab());
    w.send(&[move_to(w.at(k[0], 0.5, 0.5)), down(w.at(k[0], 0.5, 0.5))]);
    for &n in &k {
        assert!(w.kinds(n).iter().all(|&kind| kind == KindId::Quad));
        assert!(w.quads(n).len() <= 6);
    }
    let stats = w.phases.paint_stats();
    assert_eq!(stats.over_reserve, 0, "a Paint drew past its reserve");
    assert_eq!(stats.chunk_moves, 0, "a key's chunk moved");
    assert!(
        stats.writes > 0,
        "the control: the keys' segments were written"
    );
}

/// The probe feel as drawn today: each state's records are its outer shadows
/// and its face, flat at the gradient's first stop, in palette slots of
/// the root's look; the key face is bordered with its rim. No record names a
/// literal colour.
#[test]
fn probe_draws_its_recipes_flat() {
    let keys = [Spec::new(0), Spec::new(1).finish(Finish::Primary)];
    let mut w = Window::new(&THEME, &keys, &[], 2.0);
    let look = look(&w);
    let k = w.keys();
    let face = |quads: &[QuadRec]| *quads.last().expect("a face");
    let neutral = w.quads(k[0]);
    assert_eq!(neutral.len(), 3);
    assert_eq!(neutral[0].variant(), Some(QuadVariant::Shadow));
    assert_eq!(neutral[0].fill_paint(), Some(look.paint(Token::ShadowDrop)));
    assert_eq!(neutral[1].fill_paint(), Some(look.paint(Token::ShadowLift)));
    assert_eq!(
        face(&neutral).fill_paint(),
        Some(look.paint(Token::RaiseHi))
    );
    assert_eq!(
        face(&neutral).border_paint(),
        Some(look.paint(Token::RaiseRim))
    );
    assert_eq!(face(&neutral).border_width(), 1.0);
    assert_eq!(face(&neutral).radii_f32(), [10.0; 4]);
    let dome = w.quads(k[1]);
    assert_eq!(dome[0].fill_paint(), Some(look.paint(Token::AccentGlow)));
    assert_eq!(face(&dome).fill_paint(), Some(look.paint(Token::AccentHi)));
    assert_eq!(
        face(&dome).border_paint(),
        Some(look.paint(Token::PrimaryRim))
    );
    assert_eq!(face(&dome).border_width(), 1.0);
    let (a, b) = (w.at(k[0], 0.5, 0.5), w.at(k[1], 0.5, 0.5));
    w.send(&[move_to(a)]);
    assert_eq!(
        face(&w.quads(k[0])).fill_paint(),
        Some(look.paint(Token::RaiseHoverHi))
    );
    w.send(&[move_to(b), down(b)]);
    let pressed = w.quads(k[1]);
    assert_eq!(pressed.len(), 2, "the close glow and the face");
    assert_eq!(
        face(&pressed).fill_paint(),
        Some(look.paint(Token::PrimaryPrsHi))
    );
    assert_eq!(
        face(&pressed).border_paint(),
        Some(look.paint(Token::PrimaryRimPress))
    );
    for &n in &k {
        assert!(!w.quads(n).iter().any(literal), "{n:?} names a literal");
    }
    // The controls: literal fill and literal gradient end colour are both seen.
    let planted = QuadRec::new(
        [0.0; 4],
        Paint::Literal(Color::rgb(1, 2, 3)),
        RowIndex::ZERO,
    );
    assert!(literal(&planted));
    let planted_grad = QuadRec::new([0.0; 4], Paint::slot(1), RowIndex::ZERO)
        .with_gradient(Paint::Literal(Color::rgb(4, 5, 6)), 145.0);
    assert!(literal(&planted_grad));
}

/// The pixels kui-oracle rasterizes from the records, at 1x, 2x and 1.5x:
/// each state's face is its token's colour (flat, for now), the ring is
/// `Accent` between 2 and 4 points outside the key focused by Tab and
/// absent elsewhere, an idle key casts its drop below and right, and a
/// held one casts none.
#[test]
fn the_keys_pixels_at_three_scales() {
    let bg = srgb(Token::Bg).rgb;
    for scale in [1.0, 2.0, 1.5] {
        let keys = [
            Spec::new(0),
            Spec::new(1).finish(Finish::Primary),
            Spec::new(2).enabled(false),
        ];
        let mut w = Window::new(&THEME, &keys, &[], scale);
        let k = w.keys();
        let centre = |w: &Window, n| w.at(n, 0.5, 0.5);
        let ring_at = |w: &Window, n| {
            let [x0, y0, _, y1] = w.bounds(n);
            Point::new(x0 - 3.0, (y0 + y1) / 2.0)
        };
        let drop_at = |w: &Window, n| {
            let [_, _, x1, y1] = w.bounds(n);
            Point::new(x1 + 4.0, y1 + 6.0)
        };
        let frame = w.pixels();
        let px = |w: &Window, at| w.pixel(&frame, at);
        let cases = [
            (k[0], Token::RaiseHi),
            (k[1], Token::AccentHi),
            (k[2], Token::PressHi),
        ];
        for (n, token) in cases {
            let got = px(&w, centre(&w, n));
            assert!(near(got, srgb(token).rgb, 2), "{scale}x {token:?}: {got:?}");
        }
        assert!(
            near(px(&w, Point::new(2.0, 2.0)), bg, 1),
            "{scale}x background"
        );
        let drop = px(&w, drop_at(&w, k[0]));
        assert!(
            drop[0] < bg[0] && drop[1] < bg[1],
            "{scale}x idle drop: {drop:?}"
        );
        assert!(
            !near(px(&w, ring_at(&w, k[0])), srgb(Token::Accent).rgb, 40),
            "no ring yet"
        );
        // Hold the neutral key with the pointer: no outer shadow.
        let a = centre(&w, k[0]);
        w.send(&[move_to(a), down(a)]);
        let frame = w.pixels();
        let px = |w: &Window, at| w.pixel(&frame, at);
        let got = px(&w, centre(&w, k[0]));
        assert!(
            near(got, srgb(Token::PressHi).rgb, 2),
            "{scale}x held key: {got:?}"
        );
        let held = px(&w, drop_at(&w, k[0]));
        assert!(
            near(held, bg, 1),
            "{scale}x a held key casts no drop: {held:?}"
        );
        // Let go (still over it), Tab twice to the dome (clicking a button
        // leaves focus untouched) and hold it with Space.
        w.send(&[up(a)]);
        w.send(&tab());
        w.send(&tab());
        w.send(&[key(NamedKey::Space, true, false)]);
        let frame = w.pixels();
        let px = |w: &Window, at| w.pixel(&frame, at);
        let got = px(&w, centre(&w, k[0]));
        assert!(
            near(got, srgb(Token::RaiseHoverHi).rgb, 2),
            "{scale}x hovered key: {got:?}"
        );
        let ring = px(&w, ring_at(&w, k[1]));
        assert!(
            near(ring, srgb(Token::Accent).rgb, 2),
            "{scale}x ring: {ring:?}"
        );
        let got = px(&w, centre(&w, k[1]));
        assert!(
            near(got, srgb(Token::PrimaryPrsHi).rgb, 2),
            "{scale}x held dome: {got:?}"
        );
        assert!(
            !near(px(&w, ring_at(&w, k[0])), srgb(Token::Accent).rgb, 40),
            "one ring"
        );
        // The positive control: the states' faces differ.
        let faces = [
            Token::RaiseHi,
            Token::RaiseHoverHi,
            Token::PressHi,
            Token::AccentHi,
        ];
        for (i, a) in faces.iter().enumerate() {
            for b in &faces[i + 1..] {
                assert_ne!(srgb(*a).rgb, srgb(*b).rgb, "{a:?} {b:?}");
            }
        }
        assert_ne!(srgb(Token::AccentHi).rgb, srgb(Token::PrimaryPrsHi).rgb);
    }
}

/// Incremental equals fresh for the root look, key button in every state:
/// after each step, a fresh window from the same keys, given the input
/// that brings it to the same interaction, holds the same records, rows
/// and palette. Each step changes what the window holds, so no step is
/// compared with the same contents as the one before.
#[test]
fn incremental_equals_fresh_for_the_root_look() {
    /// Check `live` against a fresh window after `step`, and that the step
    /// changed its contents from `last`'s.
    fn check(live: &Window, keys: &[Spec], inputs: &[Input], step: &str, last: &mut Contents) {
        let mut fresh = Window::new(&THEME, keys, &[], 2.0);
        if !inputs.is_empty() {
            fresh.send(inputs);
        }
        let now = live.contents();
        assert!(now == fresh.contents(), "step {step}: the windows differ");
        assert!(now != *last, "step {step}: nothing changed");
        *last = now;
    }
    let mut keys = vec![
        Spec::new(0),
        Spec::new(1).finish(Finish::Primary),
        Spec::new(2).finish(Finish::Positive),
        Spec::new(3).enabled(false),
    ];
    let mut live = Window::new(&THEME, &keys, &[], 2.0);
    let k = live.keys();
    let (c0, c1) = (live.at(k[0], 0.5, 0.5), live.at(k[1], 0.5, 0.5));
    let [tab_down, tab_up] = tab();
    let mut last = (Vec::new(), Vec::new(), Vec::new());
    check(&live, &keys, &[], "idle", &mut last);
    live.send(&[move_to(c0)]);
    check(&live, &keys, &[move_to(c0)], "hover", &mut last);
    live.send(&[down(c0)]);
    check(&live, &keys, &[move_to(c0), down(c0)], "pressed", &mut last);
    live.send(&[up(c0)]);
    check(&live, &keys, &[move_to(c0)], "released", &mut last);
    live.send(&tab());
    live.send(&tab());
    let to_k1 = [move_to(c0), tab_down, tab_up, tab_down, tab_up];
    check(&live, &keys, &to_k1, "the ring on the dome", &mut last);
    live.send(&[key(NamedKey::Space, true, false)]);
    let mut held = to_k1.to_vec();
    held.push(key(NamedKey::Space, true, false));
    check(&live, &keys, &held, "the dome held by Space", &mut last);
    live.send(&[key(NamedKey::Space, false, false)]);
    check(&live, &keys, &to_k1, "Space let go", &mut last);
    keys[0] = keys[0].enabled(false);
    live.set_keys(&keys);
    let hovered = [move_to(c0), tab_down, tab_up];
    check(&live, &keys, &hovered, "hovered, then disabled", &mut last);
    keys[1] = keys[1].finish(Finish::Negative);
    live.set_keys(&keys);
    check(&live, &keys, &hovered, "a finish change", &mut last);
    live.send(&[leave()]);
    keys[0] = keys[0].enabled(true);
    live.set_keys(&keys);
    let two_tabs = [tab_down, tab_up, tab_down, tab_up];
    check(&live, &keys, &two_tabs, "enabled again", &mut last);
    keys[1] = keys[1].finish(Finish::Primary);
    live.set_keys(&keys);
    check(&live, &keys, &two_tabs, "the dome again, ringed", &mut last);
    // A lease's ask from outside a handler lands at the next dispatch.
    live.phases.lease().focus(None);
    live.send(&[]);
    check(&live, &keys, &[], "no focus", &mut last);
    live.send(&[move_to(c1)]);
    check(&live, &keys, &[move_to(c1)], "the dome hovered", &mut last);
    keys[1] = keys[1].enabled(false);
    live.set_keys(&keys);
    check(&live, &keys, &[move_to(c1)], "the dome disabled", &mut last);
    assert_eq!(live.clicks(), [0, 1]);
}

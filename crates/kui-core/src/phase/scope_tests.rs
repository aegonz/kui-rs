//! Focus scopes, Full Keyboard Access and a container's own Tab order
//! (`scope`): what Tab stops at, the member a scope gives the focus to, the
//! steps among members, and all of it against a model over random trees.

use std::collections::{HashMap, HashSet};

use super::dispatch_tests::{As, PLAIN, Pad, Win, stamp};
use super::*;
use crate::input::{Input, Key, Modifiers, NamedKey, Text};

const FOCUSABLE: NodeFlags = NodeFlags::FOCUSABLE;
const KEYS: NodeFlags = NodeFlags::KEYS;
const CONTROL: NodeFlags = NodeFlags::TAB_CONTROL;
const SCOPE: NodeFlags = NodeFlags::FOCUS_SCOPE;
const TEXT: NodeFlags = NodeFlags::TEXT_ENTRY;
/// A box every node but the ones with no size takes.
const BOX: [f32; 4] = [0.0, 0.0, 100.0, 20.0];

fn how(flags: NodeFlags) -> As {
    As { flags, ..PLAIN }
}

fn press(w: &mut Win, key: NamedKey, modifiers: Modifiers) -> Vec<String> {
    w.send(&[Input::Key {
        key: Key::Named(key),
        code: None,
        pressed: true,
        repeat: false,
        modifiers,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }])
}

/// The focus after `key`.
fn after(w: &mut Win, key: NamedKey) -> Option<NodeId> {
    press(w, key, Modifiers::NONE);
    w.phases.focused()
}

/// The focus after Shift-Tab.
fn back(w: &mut Win) -> Option<NodeId> {
    press(w, NamedKey::Tab, Modifiers::SHIFT);
    w.phases.focused()
}

/// The focus after a program asked for `node`.
fn ask(w: &mut Win, node: Option<NodeId>) -> Option<NodeId> {
    w.phases.lease().focus(node);
    w.send(&[]);
    w.phases.focused()
}

/// A window with the root taking the keys.
fn window() -> (Win, NodeId) {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    (w, root)
}

/// A scope under `parent` that steps on the arrows, going round or not.
fn scope(w: &mut Win, parent: NodeId, name: &'static str, wrap: bool) -> NodeId {
    let node = w.add(parent, name, BOX, how(SCOPE | FOCUSABLE | KEYS));
    w.phases.lease().body_mut::<Pad>(node).unwrap().steps = Some(wrap);
    node
}

/// Tab stops once at a scope, at its first member; the arrows, Home and End
/// move among the members, however deep they are; Tab and Shift-Tab leave
/// it from any of them, and come back to the one left last.
#[test]
fn a_scope_is_one_tab_stop_and_keeps_its_place() {
    let (mut w, root) = window();
    let fa = w.add(root, "fa", BOX, how(FOCUSABLE));
    let bar = scope(&mut w, root, "bar", false);
    let a = w.add(bar, "a", BOX, how(FOCUSABLE));
    let group = w.add(bar, "group", BOX, PLAIN);
    let b = w.add(group, "b", BOX, how(FOCUSABLE));
    let c = w.add(bar, "c", BOX, how(FOCUSABLE));
    let fb = w.add(root, "fb", BOX, how(FOCUSABLE));
    w.frame();
    use NamedKey::{ArrowLeft, ArrowRight, End, Home, Tab};
    assert_eq!(after(&mut w, Tab), Some(fa));
    assert_eq!(after(&mut w, Tab), Some(a), "in at the first member");
    assert_eq!(after(&mut w, ArrowRight), Some(b));
    let log = press(&mut w, ArrowRight, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(c));
    assert_eq!(
        Win::only(&log, "c gained"),
        ["c gained Keyboard visible @0 0"],
        "a step is a key's move"
    );
    let log = press(&mut w, ArrowRight, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(c), "the end: it does not go round");
    assert_eq!(Win::only(&log, "steps"), ["bar steps false"]);
    assert_eq!(after(&mut w, Home), Some(a));
    assert_eq!(after(&mut w, End), Some(c));
    assert_eq!(after(&mut w, ArrowLeft), Some(b));
    assert_eq!(after(&mut w, Tab), Some(fb), "Tab leaves the scope");
    assert_eq!(back(&mut w), Some(b), "back to the member it left");
    assert_eq!(back(&mut w), Some(fa), "and out the other way");
    assert_eq!(after(&mut w, Tab), Some(b));
    assert_eq!(ask(&mut w, Some(fa)), Some(fa));
    assert_eq!(
        ask(&mut w, Some(bar)),
        Some(b),
        "a focus asked for the scope"
    );
    w.phases.lease().body_mut::<Pad>(bar).unwrap().steps = Some(true);
    after(&mut w, End);
    assert_eq!(after(&mut w, ArrowRight), Some(a), "round the end");
    assert_eq!(after(&mut w, ArrowLeft), Some(c), "and the start");
}

/// The member a scope kept is passed for its first once it can take no
/// focus: hidden, or unmounted.
#[test]
fn a_kept_member_that_cannot_take_the_focus_gives_way() {
    let (mut w, root) = window();
    let fa = w.add(root, "fa", BOX, how(FOCUSABLE));
    let bar = scope(&mut w, root, "bar", false);
    let a = w.add(bar, "a", BOX, how(FOCUSABLE));
    let b = w.add(bar, "b", BOX, how(FOCUSABLE));
    w.frame();
    ask(&mut w, Some(b));
    assert_eq!(after(&mut w, NamedKey::Tab), Some(fa));
    w.hide(bar, 1, true);
    w.frame();
    assert_eq!(after(&mut w, NamedKey::Tab), Some(a), "it is hidden");
    ask(&mut w, Some(fa));
    w.hide(bar, 1, false);
    w.frame();
    ask(&mut w, Some(b));
    ask(&mut w, Some(fa));
    w.phases.lease().unmount(b).unwrap();
    w.frame();
    assert_eq!(after(&mut w, NamedKey::Tab), Some(a), "it is gone");
}

/// A scope in a scope is one member of it, and takes the focus back where
/// it had it; Tab leaves both.
#[test]
fn a_scope_in_a_scope_is_one_member() {
    use NamedKey::{ArrowRight, Tab};
    let (mut w, root) = window();
    let bar = scope(&mut w, root, "bar", false);
    let a = w.add(bar, "a", BOX, how(FOCUSABLE));
    let inner = w.add(bar, "inner", BOX, how(SCOPE | FOCUSABLE));
    w.add(inner, "i", BOX, how(FOCUSABLE));
    let j = w.add(inner, "j", BOX, how(FOCUSABLE));
    let z = w.add(bar, "z", BOX, how(FOCUSABLE));
    let empty = w.add(bar, "empty", BOX, how(SCOPE | FOCUSABLE));
    w.add(empty, "flat", [0.0; 4], how(FOCUSABLE));
    let fb = w.add(root, "fb", BOX, how(FOCUSABLE));
    w.frame();
    ask(&mut w, Some(j));
    assert_eq!(
        after(&mut w, ArrowRight),
        Some(z),
        "from any of its members"
    );
    assert_eq!(
        after(&mut w, ArrowRight),
        Some(z),
        "a scope with no member to give is none"
    );
    assert_eq!(after(&mut w, NamedKey::ArrowLeft), Some(j));
    assert_eq!(after(&mut w, Tab), Some(fb));
    assert_eq!(back(&mut w), Some(j));
    assert_eq!(after(&mut w, NamedKey::Home), Some(a));
    assert_eq!(
        ask(&mut w, Some(empty)),
        Some(empty),
        "it has no member to give"
    );
    assert_eq!(ask(&mut w, Some(fb)), Some(fb));
    assert_eq!(back(&mut w), Some(a), "not the empty scope it was left on");
}

/// A scope with no member shown, or only ones with no size, is no stop; a
/// node mounted in a scope is a member, whatever the scope's flags become.
#[test]
fn a_scope_with_no_member_is_passed() {
    let (mut w, root) = window();
    let fa = w.add(root, "fa", BOX, how(FOCUSABLE));
    let bar = scope(&mut w, root, "bar", false);
    w.add(bar, "a", BOX, how(FOCUSABLE));
    w.add(bar, "flat", [0.0, 0.0, 100.0, 0.0], how(FOCUSABLE));
    let fb = w.add(root, "fb", BOX, how(FOCUSABLE));
    w.hide(bar, 0, true);
    w.frame();
    ask(&mut w, Some(fa));
    assert_eq!(after(&mut w, NamedKey::Tab), Some(fb));
    assert_eq!(back(&mut w), Some(fa));
    w.phases.lease().set_flags(bar, FOCUSABLE).unwrap();
    let late = w.add(bar, "late", BOX, how(FOCUSABLE));
    w.frame();
    assert_eq!(after(&mut w, NamedKey::Tab), Some(late));
    assert_eq!(after(&mut w, NamedKey::Tab), Some(fb));
}

/// Full Keyboard Access off, Tab passes the controls and a scope of
/// controls alone, goes into a scope at its first other member, and leaves
/// the focus when no stop is left; a program and the arrows still reach a
/// control. On again, every control is a stop.
#[test]
fn without_full_keyboard_access_tab_passes_the_controls() {
    use NamedKey::{ArrowLeft, Tab};
    let (mut w, root) = window();
    let field = w.add(root, "field", BOX, how(FOCUSABLE));
    let button = w.add(root, "button", BOX, how(FOCUSABLE | CONTROL));
    let buttons = scope(&mut w, root, "buttons", false);
    let only = w.add(buttons, "only", BOX, how(FOCUSABLE | CONTROL));
    let bar = scope(&mut w, root, "bar", false);
    let tool = w.add(bar, "tool", BOX, how(FOCUSABLE | CONTROL));
    let search = w.add(bar, "search", BOX, how(FOCUSABLE));
    w.frame();
    assert!(w.phases.full_keyboard_access(), "on until told otherwise");
    w.phases.set_full_keyboard_access(false);
    assert!(!w.phases.full_keyboard_access());
    assert_eq!(after(&mut w, Tab), Some(field));
    assert_eq!(after(&mut w, Tab), Some(search), "past every control");
    assert_eq!(after(&mut w, ArrowLeft), Some(tool), "an arrow reaches one");
    assert_eq!(after(&mut w, Tab), Some(field));
    assert_eq!(back(&mut w), Some(search), "not the control it left");
    assert_eq!(ask(&mut w, Some(button)), Some(button), "a program does");
    assert_eq!(after(&mut w, Tab), Some(search));
    for node in [field, search] {
        w.phases
            .lease()
            .set_flags(node, FOCUSABLE | CONTROL)
            .unwrap();
    }
    assert_eq!(ask(&mut w, Some(button)), Some(button));
    assert_eq!(after(&mut w, Tab), Some(button), "no stop is left");
    w.phases.set_full_keyboard_access(true);
    assert_eq!(after(&mut w, Tab), Some(only));
    assert_eq!(after(&mut w, Tab), Some(search), "the member it left");
}

/// A scope of controls is one: with Full Keyboard Access off Tab passes it
/// whole, a field in it too; on, Tab enters it; a program reaches the field
/// either way.
#[test]
fn a_scope_of_controls_is_passed_whole_without_full_keyboard_access() {
    let (mut w, root) = window();
    let first = w.add(root, "first", BOX, how(FOCUSABLE));
    let bar = scope(&mut w, root, "bar", false);
    let flags = SCOPE | FOCUSABLE | KEYS | CONTROL;
    w.phases.lease().set_flags(bar, flags).unwrap();
    let field = w.add(bar, "field", BOX, how(FOCUSABLE));
    let last = w.add(root, "last", BOX, how(FOCUSABLE));
    w.frame();
    w.phases.set_full_keyboard_access(false);
    ask(&mut w, Some(first));
    assert_eq!(after(&mut w, NamedKey::Tab), Some(last), "passed whole");
    assert_eq!(back(&mut w), Some(first));
    assert_eq!(ask(&mut w, Some(bar)), Some(field), "a program reaches it");
    w.phases.set_full_keyboard_access(true);
    ask(&mut w, Some(first));
    assert_eq!(after(&mut w, NamedKey::Tab), Some(field));
}

/// A scope of controls with a member that is none stops a debug build at
/// its first arrow step: without Full Keyboard Access Tab would pass that
/// member unseen.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "a member that is no control")]
fn a_scope_of_controls_with_another_member_stops_a_debug_build() {
    let (mut w, root) = window();
    let bar = scope(&mut w, root, "bar", false);
    let flags = SCOPE | FOCUSABLE | KEYS | CONTROL;
    w.phases.lease().set_flags(bar, flags).unwrap();
    let button = w.add(bar, "button", BOX, how(FOCUSABLE | CONTROL));
    w.add(bar, "field", BOX, how(FOCUSABLE));
    w.frame();
    ask(&mut w, Some(button));
    after(&mut w, NamedKey::ArrowRight);
}

/// A scope of controls whose members are all controls steps on the arrows
/// in a debug build too.
#[test]
fn a_scope_of_controls_steps_on_the_arrows() {
    let (mut w, root) = window();
    let bar = scope(&mut w, root, "bar", false);
    let flags = SCOPE | FOCUSABLE | KEYS | CONTROL;
    w.phases.lease().set_flags(bar, flags).unwrap();
    let one = w.add(bar, "one", BOX, how(FOCUSABLE | CONTROL));
    let two = w.add(bar, "two", BOX, how(FOCUSABLE | CONTROL));
    w.frame();
    ask(&mut w, Some(one));
    assert_eq!(after(&mut w, NamedKey::ArrowRight), Some(two));
}

/// From a member that takes text, which keeps the arrows, Tab and
/// Shift-Tab step among its scope's members, then the members of the scope
/// around it, and leave the outermost at its end; without Full Keyboard
/// Access they pass the controls (F-969).
#[test]
fn tab_from_text_in_a_scope_steps_among_its_members() {
    use NamedKey::Tab;
    let (mut w, root) = window();
    let first = w.add(root, "first", BOX, how(FOCUSABLE));
    let outer = scope(&mut w, root, "outer", false);
    w.add(outer, "one", BOX, how(FOCUSABLE | CONTROL));
    let inner = scope(&mut w, outer, "inner", false);
    let x = w.add(inner, "x", BOX, how(FOCUSABLE | CONTROL));
    let text = w.add(inner, "text", BOX, how(FOCUSABLE | TEXT));
    let three = w.add(outer, "three", BOX, how(FOCUSABLE | CONTROL));
    let field = w.add(outer, "field", BOX, how(FOCUSABLE | TEXT));
    let last = w.add(root, "last", BOX, how(FOCUSABLE));
    w.frame();
    ask(&mut w, Some(text));
    assert_eq!(back(&mut w), Some(x), "its scope's previous member");
    ask(&mut w, Some(text));
    assert_eq!(after(&mut w, Tab), Some(three), "the outer scope's next");
    assert_eq!(after(&mut w, Tab), Some(last), "a control leaves as ever");

    w.phases.set_full_keyboard_access(false);
    ask(&mut w, Some(text));
    assert_eq!(after(&mut w, Tab), Some(field), "past the controls");
    assert_eq!(after(&mut w, Tab), Some(last), "the outermost end leaves");
    assert_eq!(back(&mut w), Some(field), "back where it left");
    assert_eq!(back(&mut w), Some(text), "the inner scope's member");
    assert_eq!(back(&mut w), Some(first), "no member before it takes Tab");
}

/// From a member that takes text, Tab and Shift-Tab step through its
/// scope in tree order: a container's own Tab order around the members
/// does not change it.
#[test]
fn tab_from_text_in_a_scope_keeps_tree_order_under_a_tab_order() {
    use NamedKey::Tab;
    let (mut w, root) = window();
    let bar = scope(&mut w, root, "bar", false);
    let form = w.add(bar, "form", BOX, PLAIN);
    let a = w.add(form, "a", BOX, how(FOCUSABLE | TEXT));
    let b = w.add(form, "b", BOX, how(FOCUSABLE | TEXT));
    let c = w.add(form, "c", BOX, how(FOCUSABLE | TEXT));
    w.frame();
    w.phases.lease().set_tab_order(form, &[c, b, a]);
    ask(&mut w, Some(a));
    assert_eq!(after(&mut w, Tab), Some(b), "tree order, not the form's");
    assert_eq!(after(&mut w, Tab), Some(c));
    assert_eq!(back(&mut w), Some(b));
    assert_eq!(back(&mut w), Some(a));
}

/// A field marked as a control, which Tab passes without Full Keyboard
/// Access, focused by a program: Tab and Shift-Tab count from its place.
#[test]
fn tab_from_text_tab_passes_counts_from_its_place() {
    use NamedKey::Tab;
    let (mut w, root) = window();
    let bar = scope(&mut w, root, "bar", false);
    let a = w.add(bar, "a", BOX, how(FOCUSABLE | TEXT));
    let odd = w.add(bar, "odd", BOX, how(FOCUSABLE | TEXT | CONTROL));
    let b = w.add(bar, "b", BOX, how(FOCUSABLE | TEXT));
    w.frame();
    w.phases.set_full_keyboard_access(false);
    assert_eq!(ask(&mut w, Some(odd)), Some(odd), "a program reaches it");
    assert_eq!(back(&mut w), Some(a), "the member before it");
    ask(&mut w, Some(odd));
    assert_eq!(after(&mut w, Tab), Some(b), "the member after it");
}

/// A focused member that goes, unmounted or hidden, leaves the focus to
/// another member of its scope; with none left, to the scope itself.
#[test]
fn a_focused_member_that_goes_leaves_the_focus_in_its_scope() {
    let (mut w, root) = window();
    let bar = scope(&mut w, root, "bar", false);
    let a = w.add(bar, "a", BOX, how(FOCUSABLE));
    let b = w.add(bar, "b", BOX, how(FOCUSABLE));
    let c = w.add(bar, "c", BOX, how(FOCUSABLE));
    w.frame();
    ask(&mut w, Some(c));
    ask(&mut w, Some(b));
    w.phases.lease().unmount(b).unwrap();
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(a), "unmounted: the first member");
    ask(&mut w, Some(c));
    w.hide(bar, 1, true);
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(a), "hidden: the same");
    w.hide(bar, 0, true);
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(bar), "no member left");
}

/// Tab from a focus a frame hid, before the re-test that would move it:
/// it counts from where the focus sits (its scope, or itself in a listed
/// container) and stops at no hidden node.
#[test]
fn tab_from_a_hidden_focus_counts_from_its_place() {
    let (mut w, root) = window();
    let fa = w.add(root, "fa", BOX, how(FOCUSABLE));
    let page = w.add(root, "page", BOX, PLAIN);
    let bar = scope(&mut w, page, "bar", false);
    w.add(bar, "a", BOX, how(FOCUSABLE));
    let b = w.add(bar, "b", BOX, how(FOCUSABLE));
    let form = w.add(page, "form", BOX, PLAIN);
    let c = w.add(form, "c", BOX, how(FOCUSABLE));
    let d = w.add(form, "d", BOX, how(FOCUSABLE));
    let fb = w.add(root, "fb", BOX, how(FOCUSABLE));
    w.phases.lease().set_tab_order(form, &[d, c]);
    let from = |w: &mut Win, focus: NodeId, backwards: bool| {
        w.hide(root, 1, false);
        w.frame();
        w.phases.rehover(w.now);
        assert_eq!(ask(w, Some(focus)), Some(focus));
        w.hide(root, 1, true);
        w.frame();
        assert_eq!(w.phases.focused(), Some(focus), "not re-tested yet");
        if backwards {
            back(w)
        } else {
            after(w, NamedKey::Tab)
        }
    };
    assert_eq!(from(&mut w, b, false), Some(fb), "out of a hidden scope");
    assert_eq!(from(&mut w, b, true), Some(fa));
    assert_eq!(from(&mut w, d, false), Some(fb), "out of a hidden order");
    assert_eq!(from(&mut w, d, true), Some(fa));
}

/// A container's own Tab order: the nodes listed first, wherever they are
/// in it, then its other stops in tree order, then what follows it; an
/// empty one is the tree's order again.
#[test]
#[expect(
    clippy::many_single_char_names,
    reason = "the stops are letters, as the laps read"
)]
fn a_container_puts_its_stops_in_its_own_order() {
    let (mut w, root) = window();
    let fa = w.add(root, "fa", BOX, how(FOCUSABLE));
    let form = w.add(root, "form", BOX, PLAIN);
    let a = w.add(form, "a", BOX, how(FOCUSABLE));
    let group = w.add(form, "group", BOX, PLAIN);
    let b = w.add(group, "b", BOX, how(FOCUSABLE));
    let c = w.add(group, "c", BOX, how(FOCUSABLE));
    let d = w.add(form, "d", BOX, how(FOCUSABLE));
    let fb = w.add(root, "fb", BOX, how(FOCUSABLE));
    w.frame();
    let lap = |w: &mut Win| {
        ask(w, Some(fa));
        let there: Vec<_> = (0..6).filter_map(|_| after(w, NamedKey::Tab)).collect();
        let mut again: Vec<_> = (0..6).filter_map(|_| back(w)).collect();
        again.reverse();
        again.rotate_left(1);
        assert_eq!(again, there, "Shift-Tab is the same lap backwards");
        there
    };
    assert_eq!(lap(&mut w), [a, b, c, d, fb, fa]);
    let order = |w: &mut Win, order: &[NodeId]| {
        w.phases.lease().set_tab_order(form, order);
    };
    order(&mut w, &[d, b, fb]);
    assert_eq!(lap(&mut w), [d, b, a, c, fb, fa], "`fb` is not in it");
    order(&mut w, &[d, d]);
    assert_eq!(lap(&mut w), [d, a, b, c, fb, fa], "listed twice, once");
    order(&mut w, &[group]);
    assert_eq!(lap(&mut w), [b, c, a, d, fb, fa], "a listed subtree");
    order(&mut w, &[group, d, group]);
    assert_eq!(
        lap(&mut w),
        [b, c, d, a, fb, fa],
        "a subtree listed twice, once"
    );
    order(&mut w, &[group]);
    w.hide(form, 1, true);
    w.frame();
    ask(&mut w, Some(fa));
    assert_eq!(after(&mut w, NamedKey::Tab), Some(a), "a hidden one is not");
    order(&mut w, &[b]);
    ask(&mut w, Some(fa));
    assert_eq!(
        after(&mut w, NamedKey::Tab),
        Some(a),
        "nor one in a hidden one"
    );
    // Mounted in it since the last frame: not passed over yet itself.
    let fresh = w.add(group, "fresh", BOX, how(FOCUSABLE));
    order(&mut w, &[fresh]);
    ask(&mut w, Some(fa));
    assert_eq!(
        after(&mut w, NamedKey::Tab),
        Some(a),
        "nor one mounted in a hidden one since the last frame"
    );
    w.phases.lease().unmount(fresh).expect("unmounts");
    w.hide(form, 1, false);
    w.frame();
    order(&mut w, &[]);
    assert_eq!(lap(&mut w), [a, b, c, d, fb, fa]);
}

/// A seeded generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        usize::try_from(z % n as u64).unwrap()
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// What the test knows of a node.
#[derive(Debug, Clone, Default)]
struct Known {
    parent: Option<NodeId>,
    kids: Vec<NodeId>,
    flags: NodeFlags,
    flat: bool,
    hidden: bool,
    order: Vec<NodeId>,
    /// The focus a scope kept.
    left: Option<NodeId>,
}

/// The tree as the test knows it, and what Tab does in it by the rules
/// alone: the whole order as a list.
#[derive(Debug, Default)]
struct Model {
    nodes: HashMap<NodeId, Known>,
    access: bool,
}

impl Model {
    fn up(&self, node: NodeId) -> Vec<NodeId> {
        std::iter::successors(Some(node), |at| self.nodes[at].parent).collect()
    }

    fn within(&self, node: NodeId, top: NodeId) -> bool {
        self.up(node).contains(&top)
    }

    fn shown(&self, node: NodeId) -> bool {
        self.up(node).iter().all(|at| !self.nodes[at].hidden)
    }

    fn is(&self, node: NodeId, flag: NodeFlags) -> bool {
        self.nodes[&node].flags.contains(flag)
    }

    /// Takes the focus: shown, with a size, and not a control when those
    /// are out.
    fn takes(&self, node: NodeId, controls: bool) -> bool {
        self.is(node, FOCUSABLE)
            && !self.nodes[&node].flat
            && self.shown(node)
            && (controls || !self.is(node, CONTROL))
    }

    /// The outermost scope over `node`.
    fn outer(&self, node: NodeId) -> Option<NodeId> {
        self.up(node)[1..]
            .iter()
            .rfind(|at| self.is(**at, SCOPE))
            .copied()
    }

    /// Where a focus given to `scope` goes: never to a scope, which gives
    /// its own member.
    fn member(&self, scope: NodeId, focus: Option<NodeId>, controls: bool) -> Option<NodeId> {
        let takes = |node: &NodeId| {
            *node != scope && self.within(*node, scope) && self.takes(*node, controls)
        };
        let kept = focus
            .filter(takes)
            .or_else(|| self.nodes[&scope].left.filter(takes));
        let kept = kept.and_then(|node| {
            if self.is(node, SCOPE) {
                self.member(node, focus, controls)
            } else {
                Some(node)
            }
        });
        kept.or_else(|| self.first(scope, focus, controls))
    }

    fn first(&self, top: NodeId, focus: Option<NodeId>, controls: bool) -> Option<NodeId> {
        self.nodes[&top].kids.iter().find_map(|&kid| {
            if self.is(kid, SCOPE) {
                return self
                    .takes(kid, true)
                    .then(|| self.member(kid, focus, controls))
                    .flatten();
            }
            self.takes(kid, controls)
                .then_some(kid)
                .or_else(|| self.first(kid, focus, controls))
        })
    }

    /// Every node from `top` down in Tab order, less the `taken` ones that
    /// an order above has put elsewhere.
    fn list(&self, top: NodeId, taken: &HashSet<NodeId>, out: &mut Vec<NodeId>) {
        out.push(top);
        let known = &self.nodes[&top];
        let ours: Vec<_> = known
            .order
            .iter()
            .copied()
            .filter(|at| *at != top && self.within(*at, top) && !taken.contains(at))
            .collect();
        let taken: HashSet<_> = taken.iter().copied().chain(ours.iter().copied()).collect();
        for at in ours {
            self.list(at, &taken, out);
        }
        for kid in &known.kids {
            if !taken.contains(kid) {
                self.list(*kid, &taken, out);
            }
        }
    }

    /// Where Tab goes from `focus`, or Shift-Tab.
    fn tab(&self, root: NodeId, focus: Option<NodeId>, back: bool) -> Option<NodeId> {
        let mut list = Vec::new();
        self.list(root, &HashSet::new(), &mut list);
        let from = focus.map(|node| self.outer(node).unwrap_or(node));
        // The lap starts after the focus, and does not come to it.
        if let Some(at) = list.iter().position(|&at| Some(at) == from) {
            list.rotate_left(at + 1);
            list.pop();
        }
        if back {
            list.reverse();
        }
        list.into_iter().find_map(|at| {
            if self.outer(at).is_some() {
                None
            } else if self.is(at, SCOPE) {
                self.takes(at, self.access)
                    .then(|| self.member(at, focus, self.access))
                    .flatten()
            } else {
                self.takes(at, self.access).then_some(at)
            }
        })
    }

    /// The focus moved.
    fn moved(&mut self, from: Option<NodeId>, to: Option<NodeId>) {
        let Some(from) = from.filter(|_| from != to) else {
            return;
        };
        for up in &self.up(from)[1..] {
            if self.is(*up, SCOPE) && !to.is_some_and(|to| self.within(to, *up)) {
                self.nodes.get_mut(up).unwrap().left = Some(from);
            }
        }
    }
}

/// Tab and Shift-Tab over random trees of fields, controls, scopes and
/// nested scopes, some with no size or hidden, some containers with an
/// order of their own, with Full Keyboard Access on and off: each goes
/// where the rules say. The runs reach every case.
#[test]
fn tab_goes_where_the_rules_say_over_random_trees() {
    let mut into_scopes = 0;
    let mut in_orders = 0;
    let mut stayed = 0;
    for seed in 0..48 {
        let mut rng = Rng(seed);
        let (mut w, root) = window();
        let mut model = Model {
            access: true,
            ..Model::default()
        };
        model.nodes.insert(root, Known::default());
        let mut all = vec![root];
        for _ in 0..16 {
            let parent = all[rng.below(all.len())];
            let mut flags = NodeFlags::NONE;
            if rng.chance(25) {
                flags |= SCOPE | FOCUSABLE;
                // A scope of controls, which Tab passes whole with Full
                // Keyboard Access off.
                if rng.chance(30) {
                    flags |= CONTROL;
                }
            } else if rng.chance(75) {
                flags |= FOCUSABLE;
                if rng.chance(40) {
                    flags |= CONTROL;
                }
            }
            let flat = rng.chance(12);
            let rect = if flat { [0.0; 4] } else { BOX };
            let node = w.add(parent, "node", rect, how(flags));
            model.nodes.get_mut(&parent).unwrap().kids.push(node);
            let known = Known {
                parent: Some(parent),
                flags,
                flat,
                ..Known::default()
            };
            model.nodes.insert(node, known);
            all.push(node);
        }
        w.frame();
        for step in 0..60 {
            let node = all[rng.below(all.len())];
            let before = w.phases.focused();
            let mut want = None;
            match rng.below(12) {
                0 if node != root => {
                    let parent = model.nodes[&node].parent.unwrap();
                    let at = model.nodes[&parent].kids.iter().position(|&k| k == node);
                    let hidden = !model.nodes[&node].hidden;
                    model.nodes.get_mut(&node).unwrap().hidden = hidden;
                    w.hide(parent, u32::try_from(at.unwrap()).unwrap(), hidden);
                }
                1 => {
                    let mut order: Vec<_> = (0..rng.below(4))
                        .map(|_| all[rng.below(all.len())])
                        .collect();
                    order.sort_by_key(|at| at.index());
                    order.dedup();
                    if rng.chance(50) {
                        order.reverse();
                    }
                    w.phases.tree.set_tab_order(node, order.iter().copied());
                    model.nodes.get_mut(&node).unwrap().order = order;
                }
                2 => {
                    model.access = !model.access;
                    w.phases.set_full_keyboard_access(model.access);
                }
                3 => {
                    // A scope that can take the focus hands it on.
                    let asked = rng.chance(80).then_some(node);
                    if asked.is_some() && model.is(node, SCOPE) && model.takes(node, true) {
                        want = Some(model.member(node, before, true).or(Some(node)));
                    }
                    ask(&mut w, asked);
                }
                op => {
                    let back = op % 2 == 0;
                    let to = model.tab(root, before, back).or(before);
                    let mods = if back {
                        Modifiers::SHIFT
                    } else {
                        Modifiers::NONE
                    };
                    press(&mut w, NamedKey::Tab, mods);
                    want = Some(to);
                }
            }
            let focus = w.phases.focused();
            if let Some(want) = want {
                assert_eq!(
                    focus, want,
                    "seed {seed}, step {step}, from {before:?}: {model:#?}"
                );
                stayed += usize::from(want == before);
                if let Some(to) = want {
                    into_scopes += usize::from(model.outer(to).is_some());
                    in_orders += usize::from(
                        model
                            .up(to)
                            .iter()
                            .any(|at| !model.nodes[at].order.is_empty()),
                    );
                }
            }
            model.moved(before, focus);
            w.frame();
            w.phases.rehover(w.now);
            model.moved(focus, w.phases.focused());
        }
    }
    let reached = (into_scopes, in_orders, stayed);
    assert!(
        into_scopes > 300 && in_orders > 300 && stayed > 20,
        "{reached:?}"
    );
}

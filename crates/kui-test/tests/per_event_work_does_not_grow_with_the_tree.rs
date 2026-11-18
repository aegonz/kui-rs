//! What one input event costs on the app thread while an element holds
//! focus, measured on two trees of different size.
//!
//! The owner's rule is that no input event pays a tree walk it does not
//! need. Two walks used to be paid on every event while something held focus:
//! the host's text-input query searched the tree from the root for the
//! focused element (once after each event, once more for a key event, and
//! once on every produced frame), and every dispatch forced the next frame's
//! paint-flag clear to walk the whole tree. This test dispatches one pointer
//! move and one key press to a window whose focused text field sits after a
//! few hundred rows, then runs one frame, and counts the nodes the id search
//! visited and the nodes the paint-flag clear visited. Neither may grow with
//! the number of rows.

use kui::frame::Lane;
use kui::incremental_oracle::{self, Visits};
use kui::input::{Key, KeyboardEvent, Modifiers, NamedKey, PhysicalKey};
use kui::prelude::*;
use kui::{DynView, Reactive, ReactiveContext};
use kui_test::Harness;

/// The smaller and the larger tree: rows of text above the focused field.
const SMALL_ROWS: usize = 100;
const LARGE_ROWS: usize = 400;

fn rows_then_field(rows: usize) -> impl View {
    Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
        let value = cx.state(0, String::new);
        let mut children: Vec<Box<dyn AnyView>> = (0..rows)
            .map(|index| Box::new(TextView::new(format!("row {index}"))) as Box<dyn AnyView>)
            .collect();
        children.push(Box::new(TextField::new(value).placeholder("Search")));
        DynView::new(Box::new(VStack::new(children)))
    })
}

fn count_nodes(element: &dyn AnyElement) -> u64 {
    1 + element
        .children()
        .iter()
        .map(|child| count_nodes(child.as_element()))
        .sum::<u64>()
}

/// What one event cost: the id-search visits while it was dispatched (the
/// host's sync after it included), then the id-search visits and the
/// paint-flag clear visits of the frame after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EventCost {
    dispatch_search_visits: u64,
    frame_search_visits: u64,
    frame_paint_clear_visits: u64,
}

fn measure(h: &mut Harness, event: InputEvent) -> EventCost {
    incremental_oracle::reset_visits();
    let _ = h.dispatch_unpumped(event);
    let dispatch: Visits = incremental_oracle::visits();
    incremental_oracle::reset_visits();
    let clear_before = h.paint_clear_visits();
    h.request_frame(Lane::Paint);
    h.pump();
    let frame = incremental_oracle::visits();
    EventCost {
        dispatch_search_visits: dispatch.focus_search_visits,
        frame_search_visits: frame.focus_search_visits,
        frame_paint_clear_visits: h.paint_clear_visits() - clear_before,
    }
}

/// Mount the tree, focus the field with Tab, settle, and measure one pointer
/// move over the rows and one Left-arrow press in the (empty) field.
fn measure_tree(rows: usize) -> (u64, EventCost, EventCost) {
    let mut h = Harness::builder()
        .size(800.0, 600.0)
        .deterministic_font()
        .record_dispatch(false)
        .build(move || Box::new(rows_then_field(rows)));
    h.pump_until_idle();
    h.tab();
    assert!(h.focused().is_some(), "Tab must focus the text field");
    h.request_frame(Lane::Paint);
    h.pump_until_idle();
    let nodes = count_nodes(
        h.container_mut()
            .reconciler()
            .root()
            .expect("the tree mounted"),
    );

    let timestamp = h.next_timestamp();
    let pointer = measure(
        &mut h,
        InputEvent::MouseMoved {
            x: 40.0,
            y: 30.0,
            timestamp,
        },
    );
    h.pump_until_idle();

    let timestamp = h.next_timestamp();
    let key = measure(
        &mut h,
        InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Named(NamedKey::ArrowLeft),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: None,
            },
            timestamp,
        },
    );
    assert!(h.focused().is_some(), "the field must keep focus");
    (nodes, pointer, key)
}

#[test]
fn one_event_costs_the_same_on_a_larger_tree() {
    let (small_nodes, small_pointer, small_key) = measure_tree(SMALL_ROWS);
    let (large_nodes, large_pointer, large_key) = measure_tree(LARGE_ROWS);
    eprintln!("[per-event] small tree: {small_nodes} nodes");
    eprintln!("[per-event]   pointer move: {small_pointer:?}");
    eprintln!("[per-event]   key press:    {small_key:?}");
    eprintln!("[per-event] large tree: {large_nodes} nodes");
    eprintln!("[per-event]   pointer move: {large_pointer:?}");
    eprintln!("[per-event]   key press:    {large_key:?}");
    assert!(
        large_nodes > small_nodes,
        "the larger tree must hold more nodes"
    );

    assert_eq!(
        small_pointer, large_pointer,
        "a pointer move must visit as many nodes on a {large_nodes}-node tree as on a \
         {small_nodes}-node tree"
    );
    assert_eq!(
        small_key, large_key,
        "a key press must visit as many nodes on a {large_nodes}-node tree as on a \
         {small_nodes}-node tree"
    );
}

//! The host's text-input query, which runs after every input and on every
//! produced frame while an element holds focus, resolves the focused element
//! through the container's cached focus path instead of searching the tree.

use kui::component::AnyElement;
use kui::incremental_oracle;
use kui::prelude::*;
use kui::state::Observable;
use kui::{DynView, Reactive, ReactiveContext};
use kui_test::Harness;

/// Rows of text above the focused field, so a search from the root would
/// visit each of them first.
const ROWS: usize = 100;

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

/// The host's text-input query resolves the focused field through the
/// container's cached focus path, checked by id, and searches nothing.
#[test]
fn focus_lookup_walks_no_tree_when_the_cache_is_valid() {
    let mut h = Harness::builder()
        .size(800.0, 600.0)
        .deterministic_font()
        .record_dispatch(false)
        .build(move || Box::new(rows_then_field(ROWS)));
    h.pump_until_idle();
    h.tab();
    assert!(h.focused().is_some(), "Tab must focus the text field");

    incremental_oracle::reset_visits();
    let accepts = h.container().focused_element_accepts_text_input();
    let searched = incremental_oracle::visits().focus_search_visits;
    assert!(accepts, "the focused text field accepts text input");
    assert_eq!(
        searched, 0,
        "a valid cached focus path must resolve the focused element without a search"
    );
}

/// The stack holding the rows and the field: the element with `ROWS + 1`
/// children.
fn rows_stack(element: &mut dyn AnyElement) -> Option<&mut dyn AnyElement> {
    if element.children().len() == ROWS + 1 {
        return Some(element);
    }
    element
        .children_mut()
        .iter_mut()
        .find_map(|child| rows_stack(child.as_mut()))
}

/// Siblings of the focused field reordered under the cached path, before
/// any layout refreshes it: the path's leaf is now a text row, so the id
/// check rejects it and the search finds the field where it moved.
#[test]
fn focus_lookup_falls_back_to_the_search_when_siblings_move_under_the_path() {
    let mut h = Harness::builder()
        .size(800.0, 600.0)
        .deterministic_font()
        .record_dispatch(false)
        .build(move || Box::new(rows_then_field(ROWS)));
    h.pump_until_idle();
    h.tab();
    assert!(h.focused().is_some(), "Tab must focus the text field");

    {
        let root = h
            .container_mut()
            .reconciler_mut()
            .root_mut()
            .expect("the harness has a root");
        let stack = rows_stack(root).expect("the rows and the field share one stack");
        stack.children_mut().swap(0, ROWS);
    }

    incremental_oracle::reset_visits();
    let accepts = h.container().focused_element_accepts_text_input();
    let searched = incremental_oracle::visits().focus_search_visits;
    assert!(
        accepts,
        "the moved field is still focused and accepts text input"
    );
    assert!(
        searched > 0,
        "a cached path whose leaf is no longer the focused id must fall back to the search"
    );
}

/// The focused field removed from the tree: nothing focused accepts text
/// input, though a row now sits where the cached path pointed.
#[test]
fn focus_lookup_answers_false_once_the_focused_element_is_removed() {
    let show_field = Observable::new(true);
    let show = show_field.clone();
    let mut h = Harness::builder()
        .size(800.0, 600.0)
        .deterministic_font()
        .record_dispatch(false)
        .build(move || {
            let show = show.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                let value = cx.state(0, String::new);
                let mut children: Vec<Box<dyn AnyView>> = (0..ROWS)
                    .map(|index| {
                        Box::new(TextView::new(format!("row {index}"))) as Box<dyn AnyView>
                    })
                    .collect();
                if cx.read(&show) {
                    children.insert(0, Box::new(TextField::new(value).placeholder("Search")));
                }
                DynView::new(Box::new(VStack::new(children)))
            }))
        });
    h.pump_until_idle();
    h.tab();
    assert!(h.focused().is_some(), "Tab must focus the text field");
    assert!(h.container().focused_element_accepts_text_input());

    show_field.set(false);
    h.pump_until_idle();
    assert!(
        h.focused().is_none(),
        "removing the focused field clears focus"
    );
    assert!(
        !h.container().focused_element_accepts_text_input(),
        "with the focused field gone, nothing focused accepts text input"
    );
}

/// The frame step asks for the focused caret on every produced frame while
/// IME is allowed; it resolves the field and its window bounds along the
/// cached focus path and searches nothing.
#[test]
fn the_caret_area_walks_no_tree_when_the_cache_is_valid() {
    let mut h = Harness::builder()
        .size(800.0, 600.0)
        .deterministic_font()
        .record_dispatch(false)
        .build(move || Box::new(rows_then_field(ROWS)));
    h.pump_until_idle();
    h.tab();
    let field = h.focused().expect("Tab must focus the text field");
    let bounds = h
        .container()
        .element_bounds(field)
        .expect("the field is laid out");

    incremental_oracle::reset_visits();
    let caret = h.container().focused_ime_cursor_area();
    let searched = incremental_oracle::visits().focus_search_visits;
    let caret = caret.expect("the focused field has a caret");
    assert!(
        bounds.contains_rect(&caret),
        "the caret {caret:?} lies in the field {bounds:?}, below the rows"
    );
    assert_eq!(
        searched, 0,
        "a valid cached focus path must resolve the caret without a search"
    );
}

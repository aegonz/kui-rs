//! The host's text-input query, which runs after every input and on every
//! produced frame while an element holds focus, resolves the focused element
//! through the container's cached focus path instead of searching the tree.

use kui::incremental_oracle;
use kui::prelude::*;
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

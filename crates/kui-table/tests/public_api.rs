//! Compile-time coverage for the crate-root public API.

use kui_table::TableIndex;

#[test]
fn table_index_is_reexported_from_kui_table() {
    assert_eq!(TableIndex::new(7).get(), 7);
}

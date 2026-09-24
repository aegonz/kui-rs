//! Stable identity for keyed list reconciliation.
//!
//! Implementing [`Identifiable`] for a list item lets you opt into the
//! ergonomic [`for_each_identified`] constructor and makes the item's stable
//! identity part of its type contract. This is the same shape as SwiftUI's
//! `Identifiable` protocol and React's `key` prop, formalized as a Rust trait.
//!
//! # When to use
//!
//! Reach for `Identifiable` whenever a list whose contents can be inserted,
//! removed, or reordered between frames is rendered through
//! [`ForEach`](super::ForEach). Without keys, position-based reconciliation
//! pairs the wrong child elements after a reorder — caret position, scroll
//! offset, animation phase, and focus all migrate to the wrong item silently.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::data::{Identifiable, for_each_identified};
//!
//! #[derive(Clone)]
//! struct Order { id: u64, symbol: String }
//!
//! impl Identifiable for Order {
//!     type Id = u64;
//!     fn id(&self) -> u64 { self.id }
//! }
//!
//! VStack::new((
//!     for_each_identified(orders, |order| OrderRow::new(order)),
//! ))
//! ```

use std::hash::Hash;

/// Items that carry a stable identity used for keyed list reconciliation.
///
/// The returned [`Id`](Self::Id) must be unique within a single list and
/// stable across frames for the lifetime of the item — otherwise the
/// reconciler will recreate child elements on every update and any
/// animation, focus, scroll, or input state on those children will reset.
pub trait Identifiable {
    /// The stable identifier type for this item.
    type Id: Hash + Eq;

    /// Return this item's stable identifier.
    fn id(&self) -> Self::Id;
}

macro_rules! impl_identifiable_for_self {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Identifiable for $ty {
                type Id = $ty;
                #[inline]
                fn id(&self) -> Self::Id {
                    *self
                }
            }
        )*
    };
}

impl_identifiable_for_self! {
    u8, u16, u32, u64, u128, usize,
    i8, i16, i32, i64, i128, isize,
    char, bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct Order {
        id: u64,
        #[allow(dead_code)]
        symbol: String,
    }

    impl Identifiable for Order {
        type Id = u64;

        fn id(&self) -> u64 {
            self.id
        }
    }

    #[test]
    fn user_struct_can_implement_identifiable() {
        let order = Order {
            id: 42,
            symbol: "SPY".into(),
        };
        assert_eq!(order.id(), 42);
    }

    #[test]
    fn integer_types_implement_identifiable_with_self() {
        let n: u32 = 7;
        assert_eq!(n.id(), 7);
        let n: i64 = -3;
        assert_eq!(n.id(), -3);
    }

    #[test]
    fn bool_and_char_implement_identifiable() {
        assert!(true.id());
        assert_eq!('x'.id(), 'x');
    }
}

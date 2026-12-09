//! Catalogs: one byte of namespace for what a crate numbers, and the node
//! kinds numbered in them.
//!
//! A catalog ([`CatalogId`]) is a numbered namespace with one owner: the
//! crate that declares its kinds and parts. It names node kinds, parts,
//! and later colour roles and icon sets. A node kind is
//! `catalog << 8 | local` ([`NodeKind::of`]), so kinds in different
//! catalogs never collide. One owner per id: two crates never split one id
//! into per-crate shares of its local numbers, and a catalog's kinds are a
//! sparse list of `(local, name)` pairs, not a dense table. Inside its
//! crate a const check over the list of kinds catches a duplicate
//! ([`distinct`]), and a second one keeps the list inside its catalog and
//! the local numbers it declares ([`within`]). Only listed kinds are
//! checked: a kind packed by hand elsewhere ([`NodeKind::of`]) is not.
//!
//! The ids are handed out by range:
//!
//! | Ids | Owner |
//! |---|---|
//! | `0x00` | kui-widgets ([`CatalogId::WIDGETS`]) |
//! | `0x01` | kui-widgets' dashboard catalog ([`CatalogId::DASHBOARD`]); kui-dashboard's kinds still sit in it below local `0x80` until they move to a catalog of their own |
//! | `0x02` | kui-table ([`CatalogId::TABLE`]) |
//! | `0x03` | kui-chart ([`CatalogId::CHART`]) |
//! | `0x05` | kui-icons ([`CatalogId::ICONS`], icon sets only) |
//! | `0x04`, `0x06`-`0x1F` | future KUI crates |
//! | `0x20`-`0x3F` | theme crates ([`CatalogId::theme`]): `0x20` rubber, `0x21` trough |
//! | `0x40`-`0xEF` | apps and third-party crates ([`CatalogId::app`]) |
//! | `0xF0`-`0xFE` | proofs, the reference app and benches ([`CatalogId::proof`]) |
//! | `0xFF` | tests ([`CatalogId::TEST`]) |
//!
//! A third-party crate picks an app id and says which in its docs, as with
//! the palette's app slots.

/// A one-byte namespace for node kinds, most often one crate's (see the
/// module docs for the ranges).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CatalogId(u8);

impl CatalogId {
    /// kui-widgets: its controls' kinds.
    pub const WIDGETS: Self = Self(0x00);
    /// The dashboard catalog: parts and kinds for dense panels, owned by
    /// kui-widgets (its action bay and pad family, kinds from `0x80`). One
    /// owner per id: kui-dashboard's own kinds still sit below `0x80` here
    /// until they move to a catalog of their own, and no other crate takes
    /// a share of it.
    pub const DASHBOARD: Self = Self(0x01);
    /// kui-table.
    pub const TABLE: Self = Self(0x02);
    /// kui-chart.
    pub const CHART: Self = Self(0x03);
    /// kui-icons: icon sets only, no kinds.
    pub const ICONS: Self = Self(0x05);
    /// Tests: a test body mounts with a kind from here, so it is no
    /// widget's kind. Older test bodies still use low catalog-0 numbers.
    pub const TEST: Self = Self(0xFF);

    /// Theme crate `n`: `0x20 + n`. Rubber is `theme(0)`, trough
    /// `theme(1)`.
    ///
    /// # Panics
    ///
    /// If `n` is `0x20` or more (at compile time in a const).
    #[must_use]
    pub const fn theme(n: u8) -> Self {
        assert!(n < 0x20, "a theme catalog is 0x20 + n, n below 0x20");
        Self(0x20 + n)
    }

    /// App or third-party catalog `n`: `0x40 + n`.
    ///
    /// # Panics
    ///
    /// If `n` is `0xB0` or more (at compile time in a const).
    #[must_use]
    pub const fn app(n: u8) -> Self {
        assert!(n < 0xB0, "an app catalog is 0x40 + n, n below 0xB0");
        Self(0x40 + n)
    }

    /// Proof, reference-app or bench catalog `n`: `0xF0 + n`.
    ///
    /// # Panics
    ///
    /// If `n` is `0x0F` or more (at compile time in a const).
    #[must_use]
    pub const fn proof(n: u8) -> Self {
        assert!(n < 0x0F, "a proof catalog is 0xF0 + n, n below 0x0F");
        Self(0xF0 + n)
    }

    /// The id's byte.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// What sort of node it is: `catalog << 8 | local` ([`CatalogId`]).
///
/// The crate that mounts the node numbers it. The node table stores it and
/// never reads it; tests select nodes by it and debug output prints it.
///
/// Kind `0x0000` is shared: it is kui-widgets' container kind and also
/// the default ([`NodeKind::default`]) of every node mounted without one
/// (a component, a spacer, a plain child, a placeholder root, a band
/// slot), so a node of kind `0x0000` is not always a container.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeKind(u16);

impl NodeKind {
    /// Kind `id`, packed by hand. Catalog 0's kinds keep their old numbers:
    /// `new(n)` is `of(CatalogId::WIDGETS, n)` for `n` below 256.
    #[must_use]
    pub const fn new(id: u16) -> Self {
        Self(id)
    }

    /// Kind `local` of `catalog`.
    #[must_use]
    pub const fn of(catalog: CatalogId, local: u8) -> Self {
        Self(((catalog.0 as u16) << 8) | local as u16)
    }

    /// The kind's number.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }

    /// The catalog that numbers the kind.
    #[must_use]
    pub const fn catalog(self) -> CatalogId {
        CatalogId(self.0.to_be_bytes()[0])
    }

    /// The kind's number inside its catalog.
    #[must_use]
    pub const fn local(self) -> u8 {
        self.0.to_be_bytes()[1]
    }
}

/// Whether no two of `kinds` are equal. A crate checks its list of kinds
/// with it in a const, so a duplicate fails the build (stable rustdoc does
/// not check the error code; the passing twin follows):
///
/// ```compile_fail,E0080
/// use kui_types::catalog::{CatalogId, NodeKind, distinct};
///
/// const A: NodeKind = NodeKind::of(CatalogId::TEST, 1);
/// const B: NodeKind = NodeKind::of(CatalogId::TEST, 1);
/// const _: () = assert!(distinct(&[A, B]));
/// ```
///
/// The same check over two numbers builds:
///
/// ```
/// use kui_types::catalog::{CatalogId, NodeKind, distinct};
///
/// const A: NodeKind = NodeKind::of(CatalogId::TEST, 1);
/// const B: NodeKind = NodeKind::of(CatalogId::TEST, 2);
/// const _: () = assert!(distinct(&[A, B]));
/// ```
///
/// Quadratic, for the few dozen kinds a crate numbers; it runs at compile
/// time only.
#[must_use]
pub const fn distinct(kinds: &[NodeKind]) -> bool {
    let mut i = 0;
    while i < kinds.len() {
        let mut j = i + 1;
        while j < kinds.len() {
            if kinds[i].0 == kinds[j].0 {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    true
}

/// Whether every one of `kinds` is in `catalog` with a local number from
/// `first` to `last`, both included.
///
/// It is a crate's check that its kinds stay in its own catalog and in
/// the local numbers it declares (stable rustdoc does not check the error
/// code; the passing twin follows).
///
/// ```compile_fail,E0080
/// use kui_types::catalog::{CatalogId, NodeKind, within};
///
/// const A: NodeKind = NodeKind::of(CatalogId::TEST, 1);
/// const _: () = assert!(within(&[A], CatalogId::WIDGETS, 0, 0xFF));
/// ```
///
/// The same kind checked against its own catalog builds:
///
/// ```
/// use kui_types::catalog::{CatalogId, NodeKind, within};
///
/// const A: NodeKind = NodeKind::of(CatalogId::TEST, 1);
/// const _: () = assert!(within(&[A], CatalogId::TEST, 0, 0xFF));
/// ```
#[must_use]
pub const fn within(kinds: &[NodeKind], catalog: CatalogId, first: u8, last: u8) -> bool {
    let mut i = 0;
    while i < kinds.len() {
        let kind = kinds[i];
        if kind.catalog().0 != catalog.0 || kind.local() < first || kind.local() > last {
            return false;
        }
        i += 1;
    }
    true
}

/// Declares a crate's node kinds in one catalog from one list.
///
/// It makes a constant per kind, `ALL` (every kind, in order) and `NAMES`
/// (each kind's local number and name, a sparse list for debug output).
/// The const checks run over the list the constants come from, so no
/// constant escapes them: no two kinds share a number ([`distinct`]), and
/// every kind is in the catalog and the declared local numbers
/// ([`within`]). Only listed kinds are checked: a kind packed by hand
/// elsewhere is not.
///
/// ```
/// mod kinds {
///     use kui_types::catalog::CatalogId;
///
///     kui_types::kinds! {
///         pub(crate) catalog CatalogId::app(7), locals 0..=0x7F;
///         /// A gauge.
///         GAUGE = 0;
///         NEEDLE = 1;
///     }
/// }
/// assert_eq!(kinds::NEEDLE.local(), 1);
/// assert_eq!(kinds::ALL.len(), 2);
/// assert_eq!(kinds::NAMES, &[(0, "GAUGE"), (1, "NEEDLE")]);
/// ```
///
/// The same list with two kinds on one number does not build (the error
/// code is not checked; the passing twin is the example above):
///
/// ```compile_fail
/// mod kinds {
///     use kui_types::catalog::CatalogId;
///
///     kui_types::kinds! {
///         pub(crate) catalog CatalogId::app(7), locals 0..=0x7F;
///         GAUGE = 0;
///         NEEDLE = 0;
///     }
/// }
/// ```
#[macro_export]
macro_rules! kinds {
    (
        $vis:vis catalog $catalog:expr, locals $first:literal ..= $last:literal;
        $( $(#[$meta:meta])* $name:ident = $local:literal; )*
    ) => {
        $(
            $(#[$meta])*
            $vis const $name: $crate::catalog::NodeKind =
                $crate::catalog::NodeKind::of($catalog, $local);
        )*

        /// Every kind of the list, in order: what the const checks read.
        $vis const ALL: &[$crate::catalog::NodeKind] = &[$($name),*];

        /// Each kind's local number and name, in order, for debug output.
        #[allow(dead_code, reason = "a catalog's debug output reads it; not every list has one")]
        $vis const NAMES: &[(u8, &str)] = &[$(($local, ::core::stringify!($name))),*];

        const _: () = {
            ::core::assert!(
                ALL.len() == [$(::core::stringify!($name)),*].len(),
                "every kind constant of the list is in ALL"
            );
            ::core::assert!(
                $crate::catalog::distinct(ALL),
                "two kinds of the list share a number"
            );
            ::core::assert!(
                $crate::catalog::within(ALL, $catalog, $first, $last),
                "a kind of the list is outside its catalog or its declared locals"
            );
        };
    };
}

#[cfg(test)]
mod tests {
    use super::{CatalogId, NodeKind, distinct, within};

    /// A kind packs its catalog in the high byte and its local number in
    /// the low one, and reads both back.
    #[test]
    fn a_kind_packs_and_reads_back_its_catalog_and_local() {
        let kind = NodeKind::of(CatalogId::DASHBOARD, 0x80);
        assert_eq!(kind.get(), 0x0180);
        assert_eq!(kind.catalog(), CatalogId::DASHBOARD);
        assert_eq!(kind.local(), 0x80);
        let test = NodeKind::of(CatalogId::TEST, 250);
        assert_eq!(test.get(), 0xFFFA);
        assert_eq!((test.catalog(), test.local()), (CatalogId::TEST, 250));
    }

    /// Catalog 0's kinds are the old hand-packed numbers.
    #[test]
    fn catalog_zero_keeps_the_old_numbers() {
        for n in 0..=u8::MAX {
            assert_eq!(
                NodeKind::of(CatalogId::WIDGETS, n),
                NodeKind::new(u16::from(n))
            );
        }
    }

    /// The range constructors land in their ranges, at both ends.
    #[test]
    fn the_ranges_hold_their_ids() {
        assert_eq!(CatalogId::theme(0).get(), 0x20);
        assert_eq!(CatalogId::theme(0x1F).get(), 0x3F);
        assert_eq!(CatalogId::app(0).get(), 0x40);
        assert_eq!(CatalogId::app(0xAF).get(), 0xEF);
        assert_eq!(CatalogId::proof(0).get(), 0xF0);
        assert_eq!(CatalogId::proof(0x0E).get(), 0xFE);
    }

    #[test]
    #[should_panic(expected = "a theme catalog is 0x20 + n")]
    fn a_theme_id_past_its_range_panics() {
        let _ = CatalogId::theme(std::hint::black_box(0x20));
    }

    #[test]
    #[should_panic(expected = "an app catalog is 0x40 + n")]
    fn an_app_id_past_its_range_panics() {
        let _ = CatalogId::app(std::hint::black_box(0xB0));
    }

    #[test]
    #[should_panic(expected = "a proof catalog is 0xF0 + n")]
    fn a_proof_id_past_its_range_panics() {
        let _ = CatalogId::proof(std::hint::black_box(0x0F));
    }

    /// `distinct` finds a duplicate anywhere in the list, not only side by
    /// side, and passes the same local number in two catalogs.
    #[test]
    fn distinct_finds_a_duplicate_anywhere() {
        let a = NodeKind::of(CatalogId::TEST, 1);
        let b = NodeKind::of(CatalogId::TEST, 2);
        let c = NodeKind::of(CatalogId::TEST, 3);
        assert!(distinct(&[]));
        assert!(distinct(&[a, b, c]));
        assert!(!distinct(&[a, b, c, a]));
        assert!(!distinct(&[b, c, c]));
        assert!(distinct(&[a, NodeKind::of(CatalogId::WIDGETS, 1)]));
    }

    /// `within` refuses a kind of another catalog and a local number on
    /// either side of the declared locals, and takes both ends.
    #[test]
    fn within_holds_a_list_to_its_catalog_and_locals() {
        let lo = NodeKind::of(CatalogId::DASHBOARD, 0x80);
        let hi = NodeKind::of(CatalogId::DASHBOARD, 0xFF);
        assert!(within(&[lo, hi], CatalogId::DASHBOARD, 0x80, 0xFF));
        assert!(!within(&[lo], CatalogId::DASHBOARD, 0x81, 0xFF));
        assert!(!within(&[hi], CatalogId::DASHBOARD, 0x80, 0xFE));
        assert!(!within(&[lo], CatalogId::WIDGETS, 0, 0xFF));
    }

    mod listed {
        use crate::catalog::CatalogId;

        crate::kinds! {
            pub(super) catalog CatalogId::TEST, locals 10..=20;
            FIRST = 10;
            SECOND = 12;
            LAST = 20;
        }
    }

    /// `kinds!` lists every constant it declares, first to last, in `ALL`
    /// and in `NAMES`, with the constant's own number and name.
    #[test]
    fn kinds_lists_every_constant_it_declares() {
        use listed::{ALL, FIRST, LAST, NAMES, SECOND};

        assert_eq!(ALL, &[FIRST, SECOND, LAST]);
        assert_eq!(NAMES, &[(10, "FIRST"), (12, "SECOND"), (20, "LAST")]);
        for (kind, &(local, _)) in ALL.iter().zip(NAMES) {
            assert_eq!(*kind, NodeKind::of(CatalogId::TEST, local));
        }
    }
}

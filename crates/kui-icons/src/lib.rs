//! KUI's icon set: a few hundred icons of Phosphor Icons 2.1.2 (MIT) in
//! three weights, Regular, Bold and Fill, as subsets of its fonts.
//!
//! [`PHOSPHOR`] is the set; each icon is a constant naming it by index
//! ([`CARET_DOWN`], [`MAGNIFYING_GLASS`], [`X`] and the rest), drawn in any
//! of the three weights ([`IconWeight`](kui_types::icon::IconWeight)).
//! Theme crates and apps name the icons by these constants; an index may
//! change when the list does, so none is stored.
//!
//! # Licence
//!
//! The fonts are Phosphor's, under the MIT licence ([`LICENSE`]). An app
//! that ships them ships the notice too: in its About panel or a notice
//! file. [`PHOSPHOR`] carries the text as its `licence`.
//!
//! # Adding an icon
//!
//! The subsets are committed, so a build needs neither Python nor the
//! network. `tools/icons/list.txt` names the icons; add a line there and run
//! `tools/icons/subset.sh` over the upstream release (it says what it
//! needs), which rewrites the fonts and this crate's constants, then pin
//! the new checksums it prints in `tests/subsets.rs`. `subset.sh --check`
//! regenerates into a scratch folder and compares, writing nothing.

mod names;

use kui_types::catalog::CatalogId;
use kui_types::icon::IconSet;

pub use names::*;

/// Phosphor Icons' licence text (MIT), which an app that ships these fonts
/// ships too.
pub const LICENSE: &str = include_str!("../LICENSE-phosphor.txt");

/// The Phosphor subset, in Regular, Bold and Fill.
pub static PHOSPHOR: IconSet = IconSet {
    id: CatalogId::ICONS,
    name: "Phosphor",
    faces: [
        Some(include_bytes!("../fonts/phosphor-regular.ttf")),
        Some(include_bytes!("../fonts/phosphor-bold.ttf")),
        Some(include_bytes!("../fonts/phosphor-fill.ttf")),
    ],
    codes: &names::CODES,
    licence: LICENSE,
};

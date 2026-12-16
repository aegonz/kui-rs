//! KUI's icon set: a few hundred icons of Phosphor Icons 2.1.2 (MIT) in
//! three weights, Regular, Bold and Fill, as subsets of its fonts.
//!
//! [`PHOSPHOR`] is the set; each icon is a constant naming it by index
//! ([`CARET_DOWN`], [`MAGNIFYING_GLASS`], [`X`] and the rest), drawn in any
//! of the three weights ([`IconWeight`](kui_types::icon::IconWeight)).
//! Theme crates and apps name the icons by these constants; an index may
//! change when the list does, so none is stored.
//!
//! # Weights
//!
//! Each weight's face is linked only under its feature: `regular` (68,208
//! bytes), `bold` (67,372) and `fill` (59,568), all three by default. A
//! crate names the weights it draws, and a set lacking one draws the
//! nearest it has (kui-widgets' `paint_icon`). Cargo unifies features over
//! a build, so a crate's choice is a floor: a build that also links a
//! crate naming more weights links those too. With no weight on, the crate
//! does not build.
//!
//! The defaults are for this crate built alone. An app that names icons
//! itself depends on it with `default-features = false` and the weights it
//! draws (none, if its theme's are enough: they reach it the same way);
//! with the defaults it links all three faces, whatever its theme draws.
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

#[cfg(not(any(feature = "regular", feature = "bold", feature = "fill")))]
compile_error!(
    "kui-icons links no face: turn on the features of the weights drawn \
     (`regular`, `bold`, `fill`); a set with no face draws nothing"
);

/// The Regular face, when the `regular` feature links it.
#[cfg(feature = "regular")]
const REGULAR: Option<&[u8]> = Some(include_bytes!("../fonts/phosphor-regular.ttf"));
#[cfg(not(feature = "regular"))]
const REGULAR: Option<&[u8]> = None;

/// The Bold face, when the `bold` feature links it.
#[cfg(feature = "bold")]
const BOLD: Option<&[u8]> = Some(include_bytes!("../fonts/phosphor-bold.ttf"));
#[cfg(not(feature = "bold"))]
const BOLD: Option<&[u8]> = None;

/// The Fill face, when the `fill` feature links it.
#[cfg(feature = "fill")]
const FILL: Option<&[u8]> = Some(include_bytes!("../fonts/phosphor-fill.ttf"));
#[cfg(not(feature = "fill"))]
const FILL: Option<&[u8]> = None;

/// Phosphor Icons' licence text (MIT), which an app that ships these fonts
/// ships too.
pub const LICENSE: &str = include_str!("../LICENSE-phosphor.txt");

/// The Phosphor subset, in the weights this build links: Regular, Bold and
/// Fill by default ([Weights](crate#weights)).
pub static PHOSPHOR: IconSet = IconSet {
    id: CatalogId::ICONS,
    name: "Phosphor",
    faces: [REGULAR, BOLD, FILL],
    codes: &names::CODES,
    licence: LICENSE,
};

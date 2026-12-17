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
//! bytes), `bold` (67,372) and `fill` (59,568), none by default. A crate
//! names the weights it draws, and a set lacking one draws the nearest it
//! has (kui-widgets' `paint_icon`). Cargo unifies features over a build,
//! so a crate's choice is a floor: a build that also links a crate naming
//! more weights links those too. With no weight on, the crate does not
//! build.
//!
//! An app on the facade's default theme names its icons as `kui::icons`
//! and links the weights its themes draw (Soft Rubber's Bold alone): no
//! line of its own. An app on another theme adds a `kui-icons` line to
//! name its icons, of the same version and source as its `kui` (a second
//! copy of the crate is another set): a plain one, as its themes' weights
//! reach it by unification. One that draws a weight its themes do not
//! names that weight there; a line with no feature adds no face.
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

// No weight, no face: a build stops here. A lint or doc run builds no
// binary, so clippy and rustdoc (which set `clippy` and `doc` on the crates
// they check) pass with no face. The limit: under `cargo clippy` (without
// `--no-deps`), a workspace member that depends on this crate with no weight
// lints clean too, as clippy sets `clippy` on every member it checks; its
// `cargo build` still stops here, and kui-core's dependency gate holds every
// member's line to a weight.
#[cfg(not(any(feature = "regular", feature = "bold", feature = "fill", clippy, doc)))]
compile_error!(
    "kui-icons links no face: turn on the features of the weights drawn \
     (`regular`, `bold`, `fill`), or, in an app on kui's default theme, name \
     icons through `kui::icons`; a set with no face draws nothing"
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

/// The Phosphor subset, in the weights this build links
/// ([Weights](crate#weights)).
pub static PHOSPHOR: IconSet = IconSet {
    id: CatalogId::ICONS,
    name: "Phosphor",
    faces: [REGULAR, BOLD, FILL],
    codes: &names::CODES,
    licence: LICENSE,
};

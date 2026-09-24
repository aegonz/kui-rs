//! Component preview registry.
//!
//! Pairs with the `#[kui::preview]` attribute (`kui-macros`) to give every
//! preview-tagged function a const inventory entry that a host harness can
//! enumerate and render. The framework intentionally ships only the
//! registry primitive — the actual storybook binary lives in user code so
//! consumers can wire their own theme, environment, and chrome.
//!
//! # Example
//!
//! ```ignore
//! use kui::{View, TextView, preview::{self, PreviewEntry}};
//!
//! #[kui::preview]
//! fn small_label() -> impl View {
//!     TextView::new("Preview")
//! }
//!
//! // Manually curate the list — there is no global discovery to keep
//! // proc-macro deps minimal.
//! const PREVIEWS: &[&PreviewEntry] = &[&SMALL_LABEL_PREVIEW];
//!
//! fn main() {
//!     for entry in PREVIEWS {
//!         println!("{} ({})", entry.name, entry.module_path);
//!     }
//! }
//! ```
//!
//! The macro emits a `pub static <NAME>_PREVIEW: PreviewEntry` next to the
//! original function. Users assemble their own slice of references and pass
//! it to a harness binary they own.

use crate::component::{AnyView, View};

/// Factory function emitted by `#[kui::preview]`. Returns a fresh boxed view
/// each time it is called, so the host can re-mount the preview between
/// frames or theme changes without sharing element state.
pub type PreviewFactory = fn() -> Box<dyn AnyView>;

/// A single registered preview.
///
/// All fields are populated at compile time by the `#[kui::preview]` macro.
/// `module_path` is captured from the macro call site so a harness can show
/// where the preview lives without parsing source.
#[derive(Debug, Clone, Copy)]
pub struct PreviewEntry {
    /// Short human label — defaults to the wrapped function name in
    /// `Title Case`. Macro syntax `#[preview(name = "Custom Label")]` may
    /// override this.
    pub name: &'static str,
    /// Rust module path of the preview function. Useful for grouping in a
    /// storybook's left rail.
    pub module_path: &'static str,
    /// Factory invoked to materialise the view for this preview.
    pub factory: PreviewFactory,
}

impl PreviewEntry {
    /// Build a fresh boxed view from this preview. Equivalent to
    /// `(self.factory)()` but reads better at call sites.
    #[inline]
    #[must_use]
    pub fn build_view(&self) -> Box<dyn AnyView> {
        (self.factory)()
    }
}

/// Helper for the macro: construct a boxed view from a `View`-returning
/// function. The macro routes through this so users do not have to write
/// the box-and-erase boilerplate themselves.
///
/// The returned `Box<dyn AnyView>` is the same type the reconciler accepts
/// at the root of a [`crate::view_host::ViewContainer`]; a preview harness
/// can install it directly.
#[doc(hidden)]
#[inline]
#[must_use]
pub fn make_preview_view<V: View>(f: fn() -> V) -> Box<dyn AnyView> {
    Box::new(f())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate as kui;
    use crate::component::{Empty, TextView};

    fn empty_factory() -> Box<dyn AnyView> {
        Box::new(Empty)
    }

    const SAMPLE: PreviewEntry = PreviewEntry {
        name: "Sample",
        module_path: "kui::preview::tests",
        factory: empty_factory,
    };

    #[test]
    fn preview_entry_fields_populated() {
        assert_eq!(SAMPLE.name, "Sample");
        assert_eq!(SAMPLE.module_path, "kui::preview::tests");
    }

    #[test]
    fn build_view_returns_boxed_view() {
        let _ = SAMPLE.build_view();
    }

    #[test]
    fn make_preview_view_routes_through_view_trait() {
        fn factory() -> Empty {
            Empty
        }
        let _ = make_preview_view(factory);
    }

    // End-to-end macro tests below verify the proc-macro emits a usable
    // `*_PREVIEW` static and threads `module_path!()` correctly. The `kui`
    // import alias above lets the macro's emitted `::kui::preview::...`
    // paths resolve inside this crate.

    #[kui::preview]
    fn small_label() -> impl crate::component::View {
        TextView::new("Hello")
    }

    #[kui::preview(name = "Custom Display Name")]
    fn renamed_preview() -> impl crate::component::View {
        TextView::new("Renamed")
    }

    #[test]
    fn macro_emits_preview_entry_with_title_cased_default_name() {
        assert_eq!(SMALL_LABEL_PREVIEW.name, "Small Label");
        assert!(
            SMALL_LABEL_PREVIEW.module_path.ends_with("::tests"),
            "module_path should reflect the preview's home: {}",
            SMALL_LABEL_PREVIEW.module_path,
        );
    }

    #[test]
    fn macro_name_attribute_overrides_title_case() {
        assert_eq!(RENAMED_PREVIEW_PREVIEW.name, "Custom Display Name");
    }

    #[test]
    fn macro_factory_produces_fresh_view_each_call() {
        let v1 = SMALL_LABEL_PREVIEW.build_view();
        let v2 = SMALL_LABEL_PREVIEW.build_view();
        // Boxes have distinct addresses — proves we got two separate views,
        // not a cached singleton.
        let p1: *const dyn AnyView = &raw const *v1;
        let p2: *const dyn AnyView = &raw const *v2;
        assert!(!std::ptr::eq(p1, p2));
    }
}

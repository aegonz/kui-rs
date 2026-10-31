//! Element-tree census: counts and typed lookups over a mounted tree.

use kui::component::AnyElement;
use kui::layout::Rect;
use kui_test::Harness;

/// Elements in `element`'s subtree, including itself.
pub fn count_elements(element: &dyn AnyElement) -> u64 {
    1 + element
        .children()
        .iter()
        .map(|child| count_elements(child.as_element()))
        .sum::<u64>()
}

/// Elements mounted in a harness.
pub fn harness_element_count(harness: &mut Harness) -> u64 {
    harness
        .container_mut()
        .reconciler()
        .root()
        .map_or(0, count_elements)
}

/// The first element (pre-order) whose concrete type is `E`.
pub fn find_first<E: 'static>(element: &dyn AnyElement) -> Option<&dyn AnyElement> {
    if element.as_any().is::<E>() {
        return Some(element);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_first::<E>(child.as_element()))
}

/// Whether a harness mounts an element of type `E`.
pub fn contains<E: 'static>(harness: &mut Harness) -> bool {
    harness
        .container_mut()
        .reconciler()
        .root()
        .is_some_and(|root| find_first::<E>(root).is_some())
}

/// Window-space bounds of the first element of type `E`.
pub fn bounds_of_first<E: 'static>(harness: &mut Harness) -> Option<Rect> {
    let id = {
        let root = harness.container_mut().reconciler().root()?;
        find_first::<E>(root)?.element_id()
    };
    harness.bounds_of(id)
}

#[cfg(test)]
mod tests {
    use kui::component::primitives::CanvasElement;
    use kui::{CanvasView, LayoutModifiers, TextView, VStack};
    use kui_test::Harness;

    use super::*;

    fn harness() -> Harness {
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(400.0, 300.0)
            .build(|| {
                Box::new(VStack::new((
                    TextView::new("alpha"),
                    CanvasView::new(|_, _| {}).fill_width().frame_height(100.0),
                )))
            });
        harness.pump_until_idle();
        harness
    }

    #[test]
    fn counts_every_mounted_element() {
        let mut harness = harness();
        assert!(harness_element_count(&mut harness) >= 3);
    }

    #[test]
    fn finds_a_typed_element_and_its_bounds() {
        let mut harness = harness();
        assert!(contains::<CanvasElement>(&mut harness));
        let bounds = bounds_of_first::<CanvasElement>(&mut harness).expect("canvas bounds");
        assert!((bounds.size.height - 100.0).abs() < 0.5, "{bounds:?}");
    }
}

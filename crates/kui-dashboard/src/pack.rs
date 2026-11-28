//! Where a new tile goes: the first place it fits.

use crate::tile::Rect;

/// The first place a `w`×`h` tile fits among `taken` in `cols` columns:
/// the lowest row, then the leftmost column, where it overlaps no taken
/// rect. It depends only on the set of rects taken, so the same set gives
/// the same place whatever their order. A span wider than the grid is
/// narrowed to it, and an empty one is taken as one cell. `None` when the
/// place would end past the last row a [`Rect`] can name.
///
/// A scan of the rows down to the lowest bottom edge, skipping past each
/// rect it meets: at most rows · cols · N compares, and nothing allocated.
pub(crate) fn first_fit(
    taken: impl Iterator<Item = Rect> + Clone,
    cols: u16,
    w: u16,
    h: u16,
) -> Option<Rect> {
    let cols = u32::from(cols.max(1));
    let (w, h) = (u32::from(w).clamp(1, cols), u32::from(h.max(1)));
    let bottom = taken.clone().map(Rect::bottom).max().unwrap_or(0);
    // Every row down to `bottom` is tried; at `bottom` nothing is in the way.
    for y in 0..=bottom {
        if y + h > u32::from(u16::MAX) {
            return None;
        }
        let mut x = 0;
        while x + w <= cols {
            let here = Rect::new(x as u16, y as u16, w as u16, h as u16);
            // Each column before the right edge of a rect in the way would
            // overlap it too.
            match taken
                .clone()
                .filter(|r| r.overlaps(here))
                .map(Rect::right)
                .max()
            {
                None => return Some(here),
                Some(right) => x = right,
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit(taken: &[Rect], cols: u16, w: u16, h: u16) -> Option<Rect> {
        first_fit(taken.iter().copied(), cols, w, h)
    }

    #[test]
    fn a_tile_takes_the_lowest_row_then_the_leftmost_column() {
        assert_eq!(fit(&[], 12, 3, 2), Some(Rect::new(0, 0, 3, 2)));
        let row = [Rect::new(0, 0, 3, 2), Rect::new(3, 0, 3, 2)];
        assert_eq!(fit(&row, 12, 3, 2), Some(Rect::new(6, 0, 3, 2)));
        assert_eq!(
            fit(&row, 12, 7, 1),
            Some(Rect::new(0, 2, 7, 1)),
            "too wide for the row"
        );
        // A hole between two tiles, one row tall.
        let holed = [Rect::new(0, 0, 2, 2), Rect::new(4, 0, 8, 1)];
        assert_eq!(fit(&holed, 12, 2, 1), Some(Rect::new(2, 0, 2, 1)));
        assert_eq!(
            fit(&holed, 12, 3, 1),
            Some(Rect::new(2, 1, 3, 1)),
            "beside the tall tile"
        );
    }

    #[test]
    fn the_place_depends_only_on_the_set_taken() {
        let mut taken = vec![
            Rect::new(0, 0, 4, 2),
            Rect::new(4, 0, 4, 3),
            Rect::new(8, 1, 4, 2),
            Rect::new(0, 2, 2, 2),
        ];
        let first = fit(&taken, 12, 3, 1);
        assert_eq!(first, Some(Rect::new(8, 0, 3, 1)));
        taken.reverse();
        assert_eq!(fit(&taken, 12, 3, 1), first);
        taken.swap(0, 2);
        assert_eq!(fit(&taken, 12, 3, 1), first);
    }

    #[test]
    fn spans_are_kept_inside_the_grid() {
        assert_eq!(fit(&[], 4, 9, 0), Some(Rect::new(0, 0, 4, 1)));
        assert_eq!(fit(&[], 0, 1, 1), Some(Rect::new(0, 0, 1, 1)));
        let low = [Rect::new(0, u16::MAX - 1, 1, 1)];
        assert_eq!(fit(&low, 1, 1, 1), Some(Rect::new(0, 0, 1, 1)));
        let full = [Rect::new(0, 0, 1, u16::MAX)];
        assert_eq!(fit(&full, 1, 1, 1), None, "no row left");
    }
}

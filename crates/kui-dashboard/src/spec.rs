//! A dashboard's grid: rows, gaps, margins and breakpoints.

/// One breakpoint: `cols` columns, each at least `min_col` points wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Breakpoint {
    /// Its columns.
    pub cols: u8,
    /// The narrowest a column gets before a narrower breakpoint is used,
    /// in points.
    pub min_col: u16,
}

/// A dashboard's breakpoints, widest first: 1 to [`Breakpoints::MAX`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Breakpoints {
    at: [Breakpoint; Self::MAX],
    count: u8,
}

impl Breakpoints {
    /// The most breakpoints a grid has.
    pub const MAX: usize = 4;

    /// The breakpoints `at`, widest first.
    ///
    /// # Panics
    ///
    /// When `at` is empty or longer than [`Self::MAX`], when a breakpoint
    /// has no column, or when one is not narrower than the one before it:
    /// it needs fewer columns, and less width for them (`cols · min_col`),
    /// so each needs less width than the one before.
    #[must_use]
    pub const fn new(at: &[Breakpoint]) -> Self {
        assert!(
            !at.is_empty() && at.len() <= Self::MAX,
            "a grid has 1 to 4 breakpoints"
        );
        let mut out = [Breakpoint {
            cols: 1,
            min_col: 0,
        }; Self::MAX];
        let mut i = 0;
        while i < at.len() {
            let here = at[i];
            assert!(here.cols >= 1, "a breakpoint has a column at least");
            if i > 0 {
                let wider = at[i - 1];
                assert!(
                    here.cols < wider.cols
                        && (here.cols as u32) * (here.min_col as u32)
                            < (wider.cols as u32) * (wider.min_col as u32),
                    "breakpoints go widest first: each has fewer columns, and needs less width, \
                     than the one before"
                );
            }
            out[i] = here;
            i += 1;
        }
        Self {
            at: out,
            count: at.len() as u8,
        }
    }

    /// One breakpoint: `cols` columns at least `min_col` points wide.
    #[must_use]
    pub const fn single(cols: u8, min_col: u16) -> Self {
        Self::new(&[Breakpoint { cols, min_col }])
    }

    /// The breakpoints, widest first.
    #[must_use]
    pub fn as_slice(&self) -> &[Breakpoint] {
        &self.at[..usize::from(self.count)]
    }

    /// How many there are.
    #[must_use]
    pub const fn count(&self) -> usize {
        self.count as usize
    }

    /// Breakpoint `index`, or the narrowest past the last.
    #[must_use]
    pub const fn get(&self, index: usize) -> Breakpoint {
        let last = self.count as usize - 1;
        self.at[if index < last { index } else { last }]
    }
}

/// How tiles settle when one moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Compact {
    /// Each tile rises until it meets another (gravity), once a move
    /// settles: nothing applies it yet, so a remove leaves its hole.
    #[default]
    Vertical,
    /// Tiles stay where they were put.
    None,
}

/// A dashboard's grid: the row height, gap and margin in points, the
/// breakpoints, and how tiles settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSpec {
    /// A row's height.
    pub row: u16,
    /// The gap between columns, and between rows.
    pub gap: u8,
    /// The margin around the tiles.
    pub margin: u8,
    /// The breakpoints, widest first.
    pub breakpoints: Breakpoints,
    /// How tiles settle.
    pub compact: Compact,
}

impl GridSpec {
    /// Rows of 64 points, gaps and margins of 8, and 12, 8 or 4 columns of
    /// at least 64 points.
    pub const DEFAULT: Self = Self {
        row: 64,
        gap: 8,
        margin: 8,
        breakpoints: Breakpoints::new(&[
            Breakpoint {
                cols: 12,
                min_col: 64,
            },
            Breakpoint {
                cols: 8,
                min_col: 64,
            },
            Breakpoint {
                cols: 4,
                min_col: 64,
            },
        ]),
        compact: Compact::Vertical,
    };

    /// The width breakpoint `index` needs, in points: its columns at their
    /// narrowest, the gaps between them and the two margins.
    #[must_use]
    pub fn width_of(&self, index: usize) -> f32 {
        let at = self.breakpoints.get(index);
        let cols = f32::from(at.cols);
        2.0 * f32::from(self.margin)
            + cols * f32::from(at.min_col)
            + (cols - 1.0) * f32::from(self.gap)
    }

    /// The narrowest width the grid lays out at without squeezing its
    /// columns: its narrowest breakpoint's. A window can take it as its
    /// minimum width.
    #[must_use]
    pub fn min_width(&self) -> f32 {
        self.width_of(self.breakpoints.count() - 1)
    }

    /// The breakpoint for a width of `width` points: the widest whose
    /// width fits, or the narrowest.
    #[must_use]
    pub fn breakpoint(&self, width: f32) -> usize {
        let last = self.breakpoints.count() - 1;
        (0..last)
            .find(|&index| width >= self.width_of(index))
            .unwrap_or(last)
    }
}

impl Default for GridSpec {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_widest_breakpoint_that_fits_is_taken() {
        let spec = GridSpec::DEFAULT;
        // 2·8 + 12·64 + 11·8, 2·8 + 8·64 + 7·8, 2·8 + 4·64 + 3·8.
        let widths = [872.0, 584.0, 296.0];
        assert_eq!([0, 1, 2].map(|i| spec.width_of(i)), widths);
        assert_eq!(spec.min_width(), 296.0);
        for (index, width) in widths.into_iter().enumerate() {
            assert_eq!(spec.breakpoint(width), index, "at {width}");
            assert_eq!(spec.breakpoint(width + 0.5), index, "past {width}");
        }
        assert_eq!(spec.breakpoint(871.5), 1, "just short of 12 columns");
        assert_eq!(spec.breakpoint(0.0), 2, "below every breakpoint");
        assert_eq!(spec.breakpoint(f32::NAN), 2);
        assert_eq!(spec.breakpoint(f32::INFINITY), 0);
    }

    #[test]
    fn breakpoints_are_kept_widest_first() {
        let one = Breakpoints::single(6, 40);
        assert_eq!(
            one.as_slice(),
            &[Breakpoint {
                cols: 6,
                min_col: 40
            }]
        );
        assert_eq!(one.get(3), one.get(0), "the narrowest past the last");
    }

    #[test]
    #[should_panic(expected = "breakpoints go widest first")]
    fn a_breakpoint_needs_less_width_than_the_one_before() {
        // Fewer columns, but wider ones: 8·100 > 12·64.
        let _ = Breakpoints::new(&[
            Breakpoint {
                cols: 12,
                min_col: 64,
            },
            Breakpoint {
                cols: 8,
                min_col: 100,
            },
        ]);
    }

    #[test]
    #[should_panic(expected = "a grid has 1 to 4 breakpoints")]
    fn a_grid_has_a_breakpoint() {
        let _ = Breakpoints::new(&[]);
    }
}

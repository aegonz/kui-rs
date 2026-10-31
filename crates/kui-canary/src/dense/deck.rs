//! B4's decks: 100,000 bars per chart in 1,000-bar tiles, some of them cold
//! until FetchBars warms them (`workloads.md` §5 B4).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::replay::RANGE_NS;
use crate::chart::model::{Candle, synthetic_candle};

/// Bars in one chart's deck.
pub const DECK_BARS: usize = 100_000;
/// Bars per tile.
pub const TILE_BARS: usize = 1_000;
/// Every this-many-th tile starts cold (estimate).
pub const COLD_EVERY: usize = 10;
/// Tiles on each side of the playhead FetchBars warms.
pub const WARM_RADIUS: usize = 2;

/// One chart's deck.
pub struct Deck {
    bars: Vec<Candle>,
    warm: Vec<AtomicBool>,
}

impl Deck {
    /// A deck whose prices are shifted by `seed`, every tenth tile cold.
    pub fn new(seed: usize) -> Arc<Self> {
        let shift = seed as f64 * 0.7;
        let bars = (0..DECK_BARS)
            .map(|index| {
                let mut bar = synthetic_candle(index);
                bar.open += shift;
                bar.high += shift;
                bar.low += shift;
                bar.close += shift;
                bar
            })
            .collect();
        let warm = (0..DECK_BARS / TILE_BARS)
            .map(|tile| AtomicBool::new(!tile.is_multiple_of(COLD_EVERY)))
            .collect();
        Arc::new(Self { bars, warm })
    }

    /// The deck bar under playhead `cursor_ns`.
    pub fn bar_of(cursor_ns: u64) -> usize {
        let scaled = u128::from(cursor_ns.min(RANGE_NS)) * DECK_BARS as u128 / u128::from(RANGE_NS);
        usize::try_from(scaled)
            .unwrap_or(DECK_BARS)
            .min(DECK_BARS - 1)
    }

    /// Bar `index`, warm or not.
    pub fn bar(&self, index: usize) -> Candle {
        self.bars[index.min(DECK_BARS - 1)]
    }

    /// Whether `tile` is loaded.
    pub fn is_warm(&self, tile: usize) -> bool {
        self.warm
            .get(tile)
            .is_some_and(|warm| warm.load(Ordering::Acquire))
    }

    /// Tiles not loaded yet.
    pub fn cold_tiles(&self) -> usize {
        self.warm
            .iter()
            .filter(|warm| !warm.load(Ordering::Acquire))
            .count()
    }

    /// FetchBars landed: the tiles within [`WARM_RADIUS`] of bar `bar` load.
    pub fn warm_around(&self, bar: usize) {
        let tile = bar / TILE_BARS;
        let last = (tile + WARM_RADIUS).min(self.warm.len() - 1);
        for warm in &self.warm[tile.saturating_sub(WARM_RADIUS)..=last] {
            warm.store(true, Ordering::Release);
        }
    }

    /// Fill `out` with the bars ending at bar `last`: warm tiles copy the
    /// deck, cold tiles repeat the last warm close before them (the first
    /// bar's open when the window starts cold) as a flat placeholder.
    pub fn window(&self, last: usize, out: &mut [Candle]) {
        let end = (last + 1).clamp(out.len(), DECK_BARS);
        let start = end - out.len();
        let mut flat = self.bars[start].open;
        for (slot, index) in out.iter_mut().zip(start..end) {
            if self.is_warm(index / TILE_BARS) {
                *slot = self.bars[index];
                flat = slot.close;
            } else {
                *slot = Candle {
                    time_s: self.bars[index].time_s,
                    open: flat,
                    high: flat,
                    low: flat,
                    close: flat,
                    volume: 0.0,
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_copies_warm_tiles_and_flattens_cold_ones() {
        let deck = Deck::new(0);
        let mut window = vec![deck.bar(0); 4_000];
        deck.window(5_999, &mut window);
        assert_eq!(window[0], deck.bar(2_000));
        assert_eq!(window[3_999], deck.bar(5_999));
        deck.window(13_999, &mut window);
        assert!(!deck.is_warm(10), "every tenth tile starts cold");
        assert_eq!(
            window[0].high, window[0].low,
            "a cold tile is a flat placeholder"
        );
        assert_eq!(window[1_000], deck.bar(11_000));
        deck.warm_around(10_500);
        deck.window(13_999, &mut window);
        assert_eq!(window[0], deck.bar(10_000));
        assert_eq!(deck.cold_tiles(), DECK_BARS / TILE_BARS / COLD_EVERY - 1);
    }

    #[test]
    fn a_cold_tile_holds_the_close_before_it_until_a_landing_two_tiles_away() {
        let deck = Deck::new(0);
        let mut window = vec![deck.bar(0); 4_000];
        deck.window(10_999, &mut window);
        let held = deck.bar(9_999).close;
        assert!(
            window[3_000..]
                .iter()
                .all(|bar| bar.close == held && bar.high == held && bar.volume == 0.0),
            "tile 10 holds tile 9's last close"
        );
        deck.warm_around(17_999);
        assert!(
            !deck.is_warm(20),
            "tile 17 warms two tiles above it, not three"
        );
        deck.warm_around(18_000);
        assert!(deck.is_warm(20), "tile 18 reaches tile 20");
        deck.warm_around(12_999);
        assert!(deck.is_warm(10), "tile 12 reaches tile 10");
        deck.warm_around(33_000);
        assert!(
            !deck.is_warm(30),
            "tile 33 warms two tiles below it, not three"
        );
        deck.warm_around(DECK_BARS - 1);
        assert_eq!(deck.cold_tiles(), DECK_BARS / TILE_BARS / COLD_EVERY - 2);
    }

    #[test]
    fn the_range_maps_onto_the_deck() {
        assert_eq!(Deck::bar_of(0), 0);
        assert_eq!(Deck::bar_of(RANGE_NS / 2), DECK_BARS / 2);
        assert_eq!(Deck::bar_of(RANGE_NS), DECK_BARS - 1);
        assert_eq!(Deck::bar_of(u64::MAX), DECK_BARS - 1);
    }
}

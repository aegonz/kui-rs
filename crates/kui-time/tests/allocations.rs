//! A clock's per-frame read allocates nothing: after [`prewarm`], the first
//! [`OffsetCache::offset_at`] (which runs Jiff for its span), and an hour
//! of reads and writes at four a second, which runs Jiff no more. A
//! transition's lookup is printed, not held: Jiff's, twice a year.

use kui_counters::alloc::{Counting, Snapshot};
use kui_time::{OffsetCache, TIME_BYTES, TimeFmt, Zone, prewarm};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const NS: i64 = 1_000_000_000;
/// 2026-07-15T20:24:59Z.
const JULY: i64 = 1_784_147_099 * NS;
/// 2026-11-01T06:00:00Z: New York falls back.
const FALL: i64 = 1_793_512_800 * NS;

#[test]
fn a_clock_read_allocates_nothing() {
    // The control: the counter counts this thread's allocations.
    let start = Snapshot::now();
    drop(std::hint::black_box(Box::new(7_u64)));
    let boxed = Snapshot::now().since(start);
    assert_eq!((boxed.allocs(), boxed.deallocs()), (1, 1), "control");

    prewarm();
    for zone in [Zone::NewYork, Zone::Local] {
        let mut cache = OffsetCache::new(zone);
        let mut out = [0; TIME_BYTES];
        let start = Snapshot::now();
        let _ = cache.offset_at(JULY);
        let first = Snapshot::now().since(start);
        assert_eq!(cache.lookups(), 1, "{zone:?}: the first read ran Jiff");
        assert_eq!(
            (first.allocs(), first.deallocs()),
            (0, 0),
            "{zone:?}: the first offset_at after prewarm"
        );

        let start = Snapshot::now();
        let mut written = 0;
        for k in 0..4 * 3600 {
            let local = cache.local_ns(JULY + k * NS / 4);
            written += TimeFmt::COLUMN.write(local, &mut out).0;
        }
        let hour = Snapshot::now().since(start);
        assert_eq!(written, 4 * 3600 * 12, "every write ran");
        assert_eq!(
            cache.lookups(),
            1,
            "{zone:?}: an hour in one span ran Jiff again"
        );
        assert_eq!(
            (hour.allocs(), hour.deallocs()),
            (0, 0),
            "{zone:?}: an hour of reads and writes"
        );
    }

    let mut ny = OffsetCache::new(Zone::NewYork);
    let _ = ny.offset_at(JULY);
    let start = Snapshot::now();
    let _ = ny.offset_at(FALL);
    let transition = Snapshot::now().since(start);
    eprintln!(
        "a transition's lookup: {} allocations, {} frees (recorded, not held)",
        transition.allocs(),
        transition.deallocs()
    );
}

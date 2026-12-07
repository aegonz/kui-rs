//! The paint store: the only CPU copy of the records (a frame's delta
//! carries copies of the changed segments only).
//!
//! Fixed pages of 16-byte blocks that never move and are never freed, cut
//! into power-of-two chunks from 64 B (four blocks). Each class keeps a
//! free list threaded through its free chunks' first blocks, so freeing
//! and reusing a chunk allocate nothing. A chunk no free list holds is cut
//! from the top of the last page; when it does not fit there, the page's
//! rest goes to the free lists, cut into the largest chunks it holds, and
//! a new page is made, of 64 KiB or the chunk's size if larger.

use bytemuck::{Pod, Zeroable};

/// Sixteen bytes of records: a kind run's header or part of a record.
/// Every record kind is a multiple of 16 bytes and 16-aligned.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Pod, Zeroable)]
pub(crate) struct Block(pub(crate) [u32; 4]);

/// The smallest class: 2^2 blocks, 64 B.
const MIN_CLASS: u32 = 2;
/// The fewest blocks a page holds: 64 KiB.
const PAGE_BLOCKS: u32 = 4096;
/// Classes 0 to 31; only those from [`MIN_CLASS`] are cut.
const CLASSES: usize = 32;
/// A free list's end.
const END: u32 = u32::MAX;

/// A chunk: `1 << class` blocks at block `at` of page `page`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Chunk {
    page: u32,
    at: u32,
    class: u32,
}

impl Chunk {
    /// No chunk.
    pub(crate) const NONE: Self = Self {
        page: END,
        at: 0,
        class: 0,
    };

    /// Whether this is a chunk.
    pub(crate) const fn is_some(self) -> bool {
        self.page != END
    }

    /// The blocks it holds (0 for [`Chunk::NONE`]).
    pub(crate) const fn blocks(self) -> u32 {
        if self.is_some() { 1 << self.class } else { 0 }
    }
}

/// The class of the smallest chunk holding `blocks` blocks.
pub(crate) const fn class_for(blocks: u32) -> u32 {
    let class = u32::BITS - blocks.saturating_sub(1).leading_zeros();
    if class < MIN_CLASS { MIN_CLASS } else { class }
}

/// The pages and the free lists.
#[derive(Debug)]
pub(crate) struct Store {
    pages: Vec<Box<[Block]>>,
    /// The next uncut block of the last page.
    top: u32,
    /// Each class's first free chunk, as (page, at); `page` is [`END`]
    /// when the list is empty.
    free: [(u32, u32); CLASSES],
    /// Chunks in use.
    live: u32,
}

impl Store {
    pub(crate) fn new() -> Self {
        Self {
            pages: Vec::new(),
            top: 0,
            free: [(END, 0); CLASSES],
            live: 0,
        }
    }

    /// Pages made so far.
    pub(crate) fn pages(&self) -> usize {
        self.pages.len()
    }

    /// Chunks in use.
    #[cfg(test)]
    pub(crate) const fn live(&self) -> u32 {
        self.live
    }

    /// A chunk of at least `blocks` blocks: a free one of its class, or one
    /// cut from the top of the last page (a new page when it does not fit).
    /// Returns it and whether a page was made.
    pub(crate) fn alloc(&mut self, blocks: u32) -> (Chunk, bool) {
        let class = class_for(blocks);
        self.live += 1;
        let (page, at) = self.free[class as usize];
        if page != END {
            let link = self.pages[page as usize][at as usize].0;
            self.free[class as usize] = (link[0], link[1]);
            return (Chunk { page, at, class }, false);
        }
        let size = 1u32 << class;
        let fits = self
            .pages
            .last()
            .is_some_and(|last| self.top as usize + size as usize <= last.len());
        if !fits {
            self.retire_rest();
            let len = size.max(PAGE_BLOCKS) as usize;
            self.pages
                .push(vec![Block::default(); len].into_boxed_slice());
            self.top = 0;
        }
        let chunk = Chunk {
            page: self.pages.len() as u32 - 1,
            at: self.top,
            class,
        };
        self.top += size;
        (chunk, !fits)
    }

    /// Give the last page's uncut rest to the free lists, in the largest
    /// chunks it holds.
    fn retire_rest(&mut self) {
        let Some(last) = self.pages.last() else {
            return;
        };
        let page = self.pages.len() as u32 - 1;
        let mut rest = last.len() as u32 - self.top;
        while rest >= 1 << MIN_CLASS {
            let class = u32::BITS - 1 - rest.leading_zeros();
            self.push_free(Chunk {
                page,
                at: self.top,
                class,
            });
            self.top += 1 << class;
            rest -= 1 << class;
        }
    }

    fn push_free(&mut self, chunk: Chunk) {
        let (next_page, next_at) = self.free[chunk.class as usize];
        self.pages[chunk.page as usize][chunk.at as usize] = Block([next_page, next_at, 0, 0]);
        self.free[chunk.class as usize] = (chunk.page, chunk.at);
    }

    /// Give `chunk` back to its class's free list.
    pub(crate) fn free(&mut self, chunk: Chunk) {
        if chunk.is_some() {
            self.live -= 1;
            self.push_free(chunk);
        }
    }

    /// `chunk`'s first `len` blocks.
    pub(crate) fn get(&self, chunk: Chunk, len: u32) -> &[Block] {
        if !chunk.is_some() {
            return &[];
        }
        let at = chunk.at as usize;
        &self.pages[chunk.page as usize][at..at + len as usize]
    }

    /// `chunk`'s blocks, all of them.
    pub(crate) fn get_mut(&mut self, chunk: Chunk) -> &mut [Block] {
        if !chunk.is_some() {
            return &mut [];
        }
        let at = chunk.at as usize;
        &mut self.pages[chunk.page as usize][at..at + chunk.blocks() as usize]
    }

    /// `read`'s first `len` blocks, and `write`'s blocks, all of them: two
    /// chunks, never the same one.
    pub(crate) fn read_write(
        &mut self,
        read: Chunk,
        len: u32,
        write: Chunk,
    ) -> (&[Block], &mut [Block]) {
        assert!(
            read.is_some() && write.is_some() && read != write,
            "two chunks: {read:?}, {write:?}"
        );
        debug_assert!(len <= read.blocks(), "{len} blocks of {read:?}");
        let (r, w) = (read.at as usize, write.at as usize);
        let (len, size) = (len as usize, write.blocks() as usize);
        if read.page == write.page {
            // Chunks of one page never overlap: the later one starts past
            // the end of the earlier.
            let page = &mut self.pages[read.page as usize];
            if r < w {
                let (low, high) = page.split_at_mut(w);
                (&low[r..r + len], &mut high[..size])
            } else {
                let (low, high) = page.split_at_mut(r);
                (&high[..len], &mut low[w..w + size])
            }
        } else {
            let [read_page, write_page] = self
                .pages
                .get_disjoint_mut([read.page as usize, write.page as usize])
                .expect("two pages");
            (&read_page[r..r + len], &mut write_page[w..w + size])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_round_up_to_a_power_of_two_from_four_blocks() {
        assert_eq!(class_for(0), 2);
        assert_eq!(class_for(1), 2);
        assert_eq!(class_for(4), 2);
        assert_eq!(class_for(5), 3);
        assert_eq!(class_for(8), 3);
        assert_eq!(class_for(9), 4);
        assert_eq!(class_for(4096), 12);
        assert_eq!(class_for(4097), 13);
    }

    /// `read_write` lends one chunk to read and another to write, in either
    /// order on one page and across two pages.
    #[test]
    fn read_write_lends_two_chunks_of_one_page_or_of_two() {
        let block = |v| Block([v, 0, 0, 0]);
        let mut store = Store::new();
        let (a, _) = store.alloc(4);
        let (b, _) = store.alloc(4);
        assert_eq!(a.page, b.page);
        assert!(a.at < b.at);
        store.get_mut(a)[0] = block(1);
        store.get_mut(b)[0] = block(2);
        // The earlier chunk read, the later written; then the other way.
        let (read, write) = store.read_write(a, 1, b);
        assert_eq!((read, write.len()), (&[block(1)][..], 4));
        write[1] = block(3);
        let (read, write) = store.read_write(b, 2, a);
        assert_eq!((read, write.len()), (&[block(2), block(3)][..], 4));
        write[1] = block(4);
        assert_eq!(store.get(a, 2), [block(1), block(4)]);
        // A chunk of a page of its own.
        let (c, made) = store.alloc(PAGE_BLOCKS);
        assert!(made && c.page != a.page);
        store.get_mut(c)[0] = block(5);
        let (read, write) = store.read_write(c, 1, a);
        assert_eq!((read, write.len()), (&[block(5)][..], 4));
        write[0] = block(6);
        let (read, write) = store.read_write(a, 1, c);
        assert_eq!((read, write.len()), (&[block(6)][..], PAGE_BLOCKS as usize));
    }

    #[test]
    #[should_panic(expected = "two chunks")]
    fn read_write_refuses_one_chunk_twice() {
        let mut store = Store::new();
        let (a, _) = store.alloc(4);
        let _ = store.read_write(a, 1, a);
    }

    /// A freed chunk is the next one its class hands out; another class's
    /// free chunk is not; nothing overlaps.
    #[test]
    fn freed_chunks_are_reused_by_their_class_only() {
        let mut store = Store::new();
        let (a, made) = store.alloc(3);
        assert!(made, "the first chunk makes the first page");
        let (b, made) = store.alloc(8);
        assert!(!made);
        assert_eq!((a.blocks(), b.blocks()), (4, 8));
        assert_eq!((a.at, b.at), (0, 4));
        store.get_mut(a).fill(Block([1; 4]));
        store.get_mut(b).fill(Block([2; 4]));
        assert_eq!(store.get(a, 4), &[Block([1; 4]); 4], "b did not write a");
        store.free(a);
        assert_eq!(store.live(), 1);
        let (c, _) = store.alloc(16);
        assert_eq!(c.at, 12, "a 16-block chunk is cut, not a's 4");
        let (d, _) = store.alloc(2);
        assert_eq!(d, a, "a's class takes it back");
        assert_eq!(store.pages(), 1);
    }

    /// A freed chunk serves its class before a page is made; a chunk past
    /// the last page's rest makes a new page, and the rest goes to the
    /// free lists in the largest chunks it holds, each of which then
    /// serves its class; a chunk past a page gets a page of its size.
    #[test]
    fn a_page_s_rest_is_cut_into_free_chunks() {
        let mut store = Store::new();
        let (first, made) = store.alloc(PAGE_BLOCKS - 12);
        assert!(
            made && first.blocks() == PAGE_BLOCKS,
            "the whole first page"
        );
        let (small, made) = store.alloc(4);
        assert!(made && small.page == 1, "a second page: {small:?}");
        store.free(first);
        let (again, made) = store.alloc(PAGE_BLOCKS);
        assert!(!made && again == first, "reused: {again:?}");
        let (large, made) = store.alloc(PAGE_BLOCKS);
        assert!(
            made && large.page == 2,
            "page 1's rest is too small: {large:?}"
        );
        // Page 1's rest, 4092 blocks, is one chunk of each class from 2048
        // down to 4.
        for class in (2..12).rev() {
            let (chunk, made) = store.alloc(1 << class);
            assert!(!made && chunk.page == 1, "{class}: {chunk:?}");
        }
        let (_, made) = store.alloc(4);
        assert!(made, "the rest is used up");
        let (huge, made) = store.alloc(3 * PAGE_BLOCKS);
        assert!(made);
        assert_eq!(huge.blocks(), 4 * PAGE_BLOCKS);
        assert_eq!(store.get_mut(huge).len(), 4 * PAGE_BLOCKS as usize);
        assert_eq!(store.pages(), 5);
    }
}

use alloc::alloc::{Allocator, Layout};
use core::cell::Cell;
use core::cmp::Ordering;
use core::iter;
use core::marker::PhantomData;
use core::mem;
use core::ptr::{self, NonNull};
use core::slice;

use crate::bump::Bump;
use crate::utils::{
    is_pointer_aligned_to, layout_from_size_align, round_mut_ptr_down_to,
    round_mut_ptr_up_to_unchecked, round_up_to, unchecked_next_multiple_of, NonNullRange,
};

#[repr(C)]
#[repr(align(16))]
#[derive(Debug)]
pub(crate) struct ChunkFooter {
    // Pointer to the start of this chunk allocation. This footer is always at
    // the end of the chunk.
    data: NonNull<u8>,

    // The layout of this chunk's allocation.
    layout: Layout,

    // Link to the previous chunk.
    //
    // Note that the last node in the `prev` linked list is the canonical empty
    // chunk, whose `prev` link points to itself.
    prev: Cell<NonNull<ChunkFooter>>,

    // Bump allocation finger that is always in the range `self.data..=self`.
    ptr: Cell<NonNull<u8>>,

    // The bytes allocated in all chunks so far, the canonical empty chunk has
    // a size of 0 and for all other chunks, `allocated_bytes` will be
    // the allocated_bytes of the current chunk plus the allocated bytes
    // of the `prev` chunk.
    allocated_bytes: usize,
}

/// A wrapper type for the canonical, statically allocated empty chunk.
///
/// For the canonical empty chunk to be `static`, its type must be `Sync`, which
/// is the purpose of this wrapper type. This is safe because the empty chunk is
/// immutable and never actually modified.
#[repr(transparent)]
pub(crate) struct EmptyChunkFooter(ChunkFooter);

unsafe impl Sync for EmptyChunkFooter {}

pub(crate) static EMPTY_CHUNK: EmptyChunkFooter = EmptyChunkFooter(ChunkFooter {
    // This chunk is empty (except the foot itself).
    layout: Layout::new::<ChunkFooter>(),

    // The start of the (empty) allocatable region for this chunk is itself.
    data: unsafe { NonNull::new_unchecked((&raw const EMPTY_CHUNK).cast_mut().cast::<u8>()) },

    // The end of the (empty) allocatable region for this chunk is also itself.
    ptr: Cell::new(unsafe {
        NonNull::new_unchecked((&raw const EMPTY_CHUNK).cast_mut().cast::<u8>())
    }),

    // Invariant: the last chunk footer in all `ChunkFooter::prev` linked lists
    // is the empty chunk footer, whose `prev` points to itself.
    prev: Cell::new(unsafe {
        NonNull::new_unchecked((&raw const EMPTY_CHUNK).cast_mut().cast::<ChunkFooter>())
    }),

    // Empty chunks count as 0 allocated bytes in an arena.
    allocated_bytes: 0,
});

impl EmptyChunkFooter {
    pub(crate) fn get(&'static self) -> NonNull<ChunkFooter> {
        NonNull::from(&self.0)
    }
}

impl ChunkFooter {
    #[inline]
    pub(crate) fn data(&self) -> NonNull<u8> {
        self.data
    }

    #[inline]
    pub(crate) fn layout(&self) -> Layout {
        self.layout
    }

    #[inline]
    pub(crate) fn previous(&self) -> NonNull<ChunkFooter> {
        self.prev.get()
    }

    #[inline]
    pub(crate) fn take_previous(&self) -> NonNull<ChunkFooter> {
        self.prev.replace(EMPTY_CHUNK.get())
    }

    #[inline]
    pub(crate) fn bump_ptr(&self) -> NonNull<u8> {
        let ptr = self.ptr.get();
        debug_assert!(self.chunk_range().contains(ptr));
        ptr
    }

    #[inline]
    pub(crate) fn set_bump_ptr(&self, ptr: NonNull<u8>) {
        debug_assert!(self.chunk_range().contains(ptr));
        self.ptr.set(ptr);
    }

    #[inline]
    pub(crate) fn is_last_allocation(&self, ptr: NonNull<u8>) -> bool {
        self.bump_ptr() == ptr
    }

    /// Rewind the bump pointer after the current allocation has been proven
    /// to be the allocation being resized.
    ///
    /// # Safety
    ///
    /// `delta` must advance the current bump pointer to a location within this
    /// chunk that satisfies the chunk's minimum alignment.
    #[inline]
    pub(crate) unsafe fn rewind_bump_ptr(&self, delta: usize) -> NonNull<u8> {
        let ptr = self.bump_ptr().as_ptr().add(delta);
        let ptr = NonNull::new_unchecked(ptr);
        self.set_bump_ptr(ptr);
        ptr
    }

    /// Rewind the bump pointer after deallocating the current allocation.
    ///
    /// # Safety
    ///
    /// The current bump pointer must be the start of a valid, live allocation
    /// with the given layout.
    #[inline]
    pub(crate) unsafe fn rewind_bump_ptr_after_dealloc<const MIN_ALIGN: usize>(
        &self,
        layout: Layout,
    ) -> NonNull<u8> {
        let ptr = self.bump_ptr().as_ptr().add(layout.size());
        let ptr = round_mut_ptr_up_to_unchecked(ptr, MIN_ALIGN);
        let ptr = NonNull::new_unchecked(ptr);
        self.set_bump_ptr(ptr);
        ptr
    }

    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    #[inline(always)]
    fn chunk_range(&self) -> NonNullRange {
        NonNullRange::new(self.data(), NonNull::from(self).cast::<u8>())
    }

    /// Try to allocate from this chunk's remaining bump space.
    #[inline(always)]
    pub(crate) fn try_alloc_layout<const MIN_ALIGN: usize>(
        &self,
        layout: Layout,
    ) -> Option<NonNull<u8>> {
        let ptr = self.bump_ptr().as_ptr();
        let start = self.data().as_ptr();
        let chunk_range = self.chunk_range();
        debug_assert!(
            chunk_range.contains(self.bump_ptr()),
            "start pointer {start:#p} should be less than or equal to bump pointer {ptr:#p}"
        );
        debug_assert!(
            is_pointer_aligned_to(ptr, MIN_ALIGN),
            "bump pointer {ptr:#p} should be aligned to the minimum alignment of {MIN_ALIGN:#x}"
        );

        // This `match` should be boiled away by LLVM: `MIN_ALIGN` is a
        // constant and the layout's alignment is also constant in practice
        // after inlining.
        let aligned_ptr = match layout.align().cmp(&MIN_ALIGN) {
            Ordering::Less => {
                // We need to round the size up to a multiple of `MIN_ALIGN`
                // to preserve the minimum alignment. This might overflow
                // since we cannot rely on `Layout`'s guarantees.
                let aligned_size = round_up_to(layout.size(), MIN_ALIGN)?;

                let capacity = chunk_range.distance_from_start(self.bump_ptr());
                if aligned_size > capacity {
                    return None;
                }

                ptr.wrapping_sub(aligned_size)
            }
            Ordering::Equal => {
                // `Layout` guarantees that rounding the size up to its
                // align cannot overflow (but does not guarantee that the
                // size is initially a multiple of the alignment, which is
                // why we need to do this rounding).
                let aligned_size =
                    unsafe { unchecked_next_multiple_of(layout.size(), layout.align()) };

                let capacity = chunk_range.distance_from_start(self.bump_ptr());
                if aligned_size > capacity {
                    return None;
                }

                ptr.wrapping_sub(aligned_size)
            }
            Ordering::Greater => {
                // `Layout` guarantees that rounding the size up to its
                // align cannot overflow (but does not guarantee that the
                // size is initially a multiple of the alignment, which is
                // why we need to do this rounding).
                let aligned_size =
                    unsafe { unchecked_next_multiple_of(layout.size(), layout.align()) };

                let aligned_ptr = round_mut_ptr_down_to(ptr, layout.align());
                let aligned_ptr_nonnull = NonNull::new(aligned_ptr)?;
                let capacity = if chunk_range.contains(aligned_ptr_nonnull) {
                    chunk_range.distance_from_start(aligned_ptr_nonnull)
                } else {
                    return None;
                };
                if aligned_size > capacity {
                    return None;
                }

                aligned_ptr.wrapping_sub(aligned_size)
            }
        };

        debug_assert!(
            is_pointer_aligned_to(aligned_ptr, layout.align()),
            "pointer {aligned_ptr:#p} should be aligned to layout alignment of {:#}",
            layout.align()
        );
        debug_assert!(
            is_pointer_aligned_to(aligned_ptr, MIN_ALIGN),
            "pointer {aligned_ptr:#p} should be aligned to minimum alignment of {:#}",
            MIN_ALIGN
        );
        debug_assert!(
            NonNull::new(aligned_ptr).map_or(false, |ptr| chunk_range.contains(ptr))
                && aligned_ptr <= ptr,
            "pointer {aligned_ptr:#p} should be in range {start:#p}..{ptr:#p}"
        );

        debug_assert!(!aligned_ptr.is_null());
        let aligned_ptr = NonNull::new(aligned_ptr)?;

        self.set_bump_ptr(aligned_ptr);
        Some(aligned_ptr)
    }

    /// Returns this chunk's currently allocated region as a raw slice.
    ///
    /// The region can contain uninitialized padding, so callers must not turn
    /// it into a reference without separately establishing that all bytes are
    /// initialized and that the required aliasing guarantees hold.
    pub(crate) fn allocated_region(&self) -> NonNull<[u8]> {
        let data = self.data().as_ptr();
        let ptr = self.bump_ptr();
        debug_assert!(data <= ptr.as_ptr());
        debug_assert!(ptr.as_ptr().cast_const() <= core::ptr::from_ref(self).cast::<u8>());
        let range = NonNullRange::new(ptr, NonNull::from(self).cast::<u8>());
        let len = range.len();
        NonNull::slice_from_raw_parts(ptr, len)
    }

    /// Is this chunk the last empty chunk?
    pub(crate) fn is_empty(&self) -> bool {
        ptr::eq(self, EMPTY_CHUNK.get().as_ptr())
    }

    /// Reset a chunk footer after retaining it for reuse.
    ///
    /// # Safety
    ///
    /// `footer` must point to a live, initialized footer that is exclusively
    /// accessible for the duration of this operation.
    #[inline]
    pub(crate) unsafe fn reset_for_reuse(mut footer: NonNull<ChunkFooter>) {
        let footer_ref = footer.as_ref();
        footer_ref.ptr.set(footer.cast());
        let allocated_bytes = footer_ref.layout.size() - FOOTER_SIZE;
        footer.as_mut().allocated_bytes = allocated_bytes;
    }

    /// Reset a chunk footer to a retained previous footer.
    ///
    /// # Safety
    ///
    /// `footer` and `previous` must point to distinct live, initialized footers.
    /// `footer` must be exclusively accessible for the duration of this operation,
    /// and `previous` must remain live and accessible while its accounting is read.
    #[inline]
    pub(crate) unsafe fn reset_to_previous(
        mut footer: NonNull<ChunkFooter>,
        previous: NonNull<ChunkFooter>,
    ) {
        let allocated_bytes = {
            let footer_ref = footer.as_ref();
            footer_ref.prev.set(previous);
            footer_ref.ptr.set(footer.cast());
            footer_ref.layout.size() - FOOTER_SIZE + previous.as_ref().allocated_bytes
        };
        footer.as_mut().allocated_bytes = allocated_bytes;
    }

    /// Initialize a footer in an allocated chunk.
    ///
    /// # Safety
    ///
    /// `data` must be the non-null pointer returned for `layout`, and
    /// `new_size_without_footer` must place the footer within that allocation,
    /// with enough space for a `ChunkFooter` at that offset. The footer address
    /// must be properly aligned, and `prev` must point to a live footer.
    #[inline]
    pub(crate) unsafe fn initialize_at<const MIN_ALIGN: usize>(
        data: NonNull<u8>,
        layout: Layout,
        new_size_without_footer: usize,
        prev: NonNull<ChunkFooter>,
    ) -> NonNull<ChunkFooter> {
        // The `ChunkFooter` is at the end of the chunk.
        let footer_ptr = data.as_ptr().add(new_size_without_footer);
        debug_assert_eq!(data.as_ptr().addr() % layout.align(), 0);
        debug_assert_eq!(footer_ptr.addr() % CHUNK_ALIGN, 0);
        let footer_ptr = footer_ptr.cast::<ChunkFooter>();
        let range = NonNullRange::new(data, NonNull::new_unchecked(footer_ptr.cast()));

        // The bump pointer is initialized to the end of the range we will bump
        // out of, rounded down to the minimum alignment. It is the
        // `NewChunkMemoryDetails` constructor's responsibility to ensure that
        // even after this rounding we have enough non-zero capacity in the
        // chunk.
        let ptr = round_mut_ptr_down_to(footer_ptr.cast::<u8>(), MIN_ALIGN);
        debug_assert_eq!(ptr.addr() % MIN_ALIGN, 0);
        debug_assert!(
            range.contains(NonNull::new_unchecked(ptr)),
            "bump pointer {ptr:#p} should still be greater than or equal to the \
             start of the bump chunk {data:#p}"
        );
        debug_assert_eq!(
            range.distance_from_start(NonNull::new_unchecked(ptr)),
            new_size_without_footer
        );

        let ptr = Cell::new(NonNull::new_unchecked(ptr));

        // The `allocated_bytes` of a new chunk counts the total size
        // of the chunks, not how much of the chunks are used.
        let allocated_bytes = prev.as_ref().allocated_bytes() + new_size_without_footer;

        ptr::write(
            footer_ptr,
            ChunkFooter {
                data,
                layout,
                prev: Cell::new(prev),
                ptr,
                allocated_bytes,
            },
        );

        NonNull::new_unchecked(footer_ptr)
    }
}

/// Deallocate the full chunk list.
#[inline]
pub(crate) unsafe fn dealloc_chunk_list<A: Allocator>(allocator: &A, chunk: NonNull<ChunkFooter>) {
    dealloc_chunks_until_stop(allocator, chunk, EMPTY_CHUNK.get());
}

/// Keep deallocating chunks until we get to `stop_chunk`, which is retained.
#[inline]
pub(crate) unsafe fn dealloc_chunks_until_stop<A: Allocator>(
    allocator: &A,
    mut current_chunk: NonNull<ChunkFooter>,
    stop_chunk: NonNull<ChunkFooter>,
) {
    while current_chunk != stop_chunk {
        assert!(
            !current_chunk.as_ref().is_empty(),
            "Hit the empty chunk while deallocating chunks! This indicates an invalid \
             `Bump::reset_to_raw_checkpoint` invocation."
        );
        let f = current_chunk;
        current_chunk = f.as_ref().previous();
        allocator.deallocate(f.as_ref().data(), f.as_ref().layout());
    }
}

// The typical page size these days.
//
// Note that we don't need to exactly match page size for correctness, and it is
// okay if this is smaller than the real page size in practice. It isn't worth
// the portability concerns and lack of const propagation that dynamically
// looking up the actual page size implies.
pub(crate) const TYPICAL_PAGE_SIZE: usize = 0x1000;

// We only support alignments of up to 16 bytes for iter_allocated_chunks.
const SUPPORTED_ITER_ALIGNMENT: usize = 16;
pub(crate) const CHUNK_ALIGN: usize = SUPPORTED_ITER_ALIGNMENT;
pub(crate) const FOOTER_SIZE: usize = mem::size_of::<ChunkFooter>();

// Assert that `ChunkFooter` is at the supported alignment. This will give a
// compile time error if it is not the case
const _FOOTER_ALIGN_ASSERTION: () = {
    assert!(mem::align_of::<ChunkFooter>() == CHUNK_ALIGN);
};

// Maximum typical overhead per allocation imposed by allocators.
const MALLOC_OVERHEAD: usize = 16;

// This is the overhead from malloc, footer and alignment. For instance, if
// we want to request a chunk of memory that has at least X bytes usable for
// allocations (where X is aligned to CHUNK_ALIGN), then we expect that the
// after adding a footer, malloc overhead and alignment, the chunk of memory
// the allocator actually sets aside for us is X+OVERHEAD rounded up to the
// nearest suitable size boundary.
pub(crate) const OVERHEAD: usize = match round_up_to(MALLOC_OVERHEAD + FOOTER_SIZE, CHUNK_ALIGN) {
    Some(x) => x,
    None => panic!(),
};

// The target size of our first allocation, including our overhead. The
// available bump capacity will be smaller.
const FIRST_ALLOCATION_GOAL: usize = 1 << 9;

// The actual size of the first allocation is going to be a bit smaller than the
// goal. We need to make room for the footer, and we also need take the
// alignment into account. We're trying to avoid this kind of situation:
// https://blog.mozilla.org/nnethercote/2011/08/05/clownshoes-available-in-sizes-2101-and-up/
pub(crate) const DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER: usize = FIRST_ALLOCATION_GOAL - OVERHEAD;

/// The memory size and alignment details for a potential new chunk
/// allocation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewChunkMemoryDetails {
    new_size_without_footer: usize,
    align: usize,
    size: usize,
}

/// Allocate a new chunk and return its initialized footer.
///
/// If given, `layouts` is a tuple of the current chunk size and the
/// layout of the allocation request that triggered us to fall back to
/// allocating a new chunk of memory.
pub(crate) unsafe fn new_chunk<const MIN_ALIGN: usize, A: Allocator>(
    new_chunk_memory_details: NewChunkMemoryDetails,
    requested_layout: Layout,
    prev: NonNull<ChunkFooter>,
    allocator: &A,
) -> Option<NonNull<ChunkFooter>> {
    let NewChunkMemoryDetails {
        new_size_without_footer,
        align,
        size,
    } = new_chunk_memory_details;

    let layout = layout_from_size_align(size, align).ok()?;

    debug_assert!(size >= requested_layout.size());

    let data = allocator.allocate(layout).ok()?.cast::<u8>();
    Some(ChunkFooter::initialize_at::<MIN_ALIGN>(
        data,
        layout,
        new_size_without_footer,
        prev,
    ))
}

impl NewChunkMemoryDetails {
    /// Determine the memory details including final size, alignment and final
    /// size without footer for a new chunk that would be allocated to fulfill
    /// an allocation request.
    pub(crate) fn new<const MIN_ALIGN: usize>(
        new_size_without_footer: Option<usize>,
        requested_layout: Layout,
    ) -> Option<NewChunkMemoryDetails> {
        // We must have `CHUNK_ALIGN` or better alignment...
        let align = CHUNK_ALIGN
            // and we have to have at least our configured minimum alignment...
            .max(MIN_ALIGN)
            // and make sure we satisfy the requested allocation's alignment.
            .max(requested_layout.align());

        let mut new_size_without_footer =
            new_size_without_footer.unwrap_or(DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER);

        let requested_size = round_up_to(requested_layout.size(), align)
            .unwrap_or_else(crate::utils::allocation_size_overflow);
        new_size_without_footer = new_size_without_footer.max(requested_size);

        // We want our allocations to play nice with the memory allocator, and
        // waste as little memory as possible. For small allocations, this means
        // that the entire allocation including the chunk footer and mallocs
        // internal overhead is as close to a power of two as we can go without
        // going over. For larger allocations, we only need to get close to a
        // page boundary without going over.
        if new_size_without_footer < TYPICAL_PAGE_SIZE {
            new_size_without_footer =
                (new_size_without_footer + OVERHEAD).next_power_of_two() - OVERHEAD;
        } else {
            new_size_without_footer =
                round_up_to(new_size_without_footer + OVERHEAD, TYPICAL_PAGE_SIZE)? - OVERHEAD;
        }

        debug_assert_eq!(align % CHUNK_ALIGN, 0);
        debug_assert_eq!(new_size_without_footer % CHUNK_ALIGN, 0);
        let size = new_size_without_footer
            .checked_add(FOOTER_SIZE)
            .unwrap_or_else(crate::utils::allocation_size_overflow);

        Some(NewChunkMemoryDetails {
            new_size_without_footer,
            size,
            align,
        })
    }

    /// Whether a request to allocate a new chunk with a given size for a given
    /// requested layout will fit under the allocation limit set on a `Bump`.
    pub(crate) fn fits_under_limit(&self, allocation_limit_remaining: Option<usize>) -> bool {
        allocation_limit_remaining
            .map(|allocation_limit_left| allocation_limit_left >= self.new_size_without_footer)
            .unwrap_or(true)
    }
}

/// An iterator over each chunk of allocated memory that
/// an arena has bump allocated into.
///
/// The chunks are returned ordered by allocation time, with the most recently
/// allocated chunk being returned first.
///
/// The values inside each chunk are also ordered by allocation time, with the most
/// recent allocation being earlier in the slice.
///
/// This struct is created by the [`iter_allocated_chunks`] method on
/// [`Bump`]. See that function for a safety description regarding reading from the returned items.
///
/// [`Bump`]: struct.Bump.html
/// [`iter_allocated_chunks`]: struct.Bump.html#method.iter_allocated_chunks
#[derive(Debug)]
pub struct ChunkIter<'a, const MIN_ALIGN: usize = 1> {
    pub(crate) raw: ChunkRawIter<'a, MIN_ALIGN>,
    pub(crate) bump: PhantomData<&'a mut Bump>,
}

impl<'a, const MIN_ALIGN: usize> Iterator for ChunkIter<'a, MIN_ALIGN> {
    type Item = &'a [mem::MaybeUninit<u8>];

    fn next(&mut self) -> Option<Self::Item> {
        unsafe {
            let region = self.raw.next()?;
            let ptr = region.cast::<mem::MaybeUninit<u8>>().as_ptr().cast_const();
            let slice = slice::from_raw_parts(ptr, region.len());
            Some(slice)
        }
    }
}

impl<'a, const MIN_ALIGN: usize> iter::FusedIterator for ChunkIter<'a, MIN_ALIGN> {}

/// An iterator over raw slices of chunks of allocated memory that this arena
/// has bump allocated into.
///
/// See [`ChunkIter`] for details regarding the returned chunks.
///
/// This struct is created by the [`iter_allocated_chunks_raw`] method on
/// [`Bump`]. See that function for a safety description regarding reading from
/// the returned items.
///
/// [`Bump`]: struct.Bump.html
/// [`iter_allocated_chunks_raw`]: struct.Bump.html#method.iter_allocated_chunks_raw
#[derive(Debug)]
pub struct ChunkRawIter<'a, const MIN_ALIGN: usize = 1> {
    pub(crate) footer: NonNull<ChunkFooter>,
    pub(crate) bump: PhantomData<&'a Bump<MIN_ALIGN>>,
}

impl<const MIN_ALIGN: usize> Iterator for ChunkRawIter<'_, MIN_ALIGN> {
    type Item = NonNull<[u8]>;

    #[inline]
    fn next(&mut self) -> Option<NonNull<[u8]>> {
        unsafe {
            let foot = self.footer.as_ref();
            if foot.is_empty() {
                return None;
            }
            let region = foot.allocated_region();
            self.footer = foot.previous();
            Some(region)
        }
    }
}

impl<const MIN_ALIGN: usize> iter::FusedIterator for ChunkRawIter<'_, MIN_ALIGN> {}

// NB: Only tests which require private types, fields, or methods should be in
// here. Anything that can just be tested via public API surface should be in
// `bumpalo/tests/all/*`.
#[cfg(test)]
mod tests {
    use super::*;

    // Uses private type `ChunkFooter`.
    #[test]
    // Assertion relies on 64-bit layout assumptions
    #[cfg(target_pointer_width = "64")]
    fn chunk_footer_is_five_words() {
        assert_eq!(mem::size_of::<ChunkFooter>(), mem::size_of::<usize>() * 6);
    }

    // Uses private `DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER` and `FOOTER_SIZE`.
    #[test]
    fn allocated_bytes() {
        let mut b = Bump::with_capacity(1);

        assert_eq!(b.allocated_bytes(), DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER);
        assert_eq!(
            b.allocated_bytes_including_metadata(),
            DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER + FOOTER_SIZE
        );

        b.reset();

        assert_eq!(b.allocated_bytes(), DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER);
        assert_eq!(
            b.allocated_bytes_including_metadata(),
            DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER + FOOTER_SIZE
        );
    }
}

use alloc::alloc::{Allocator, Global, Layout};
use core::cell::Cell;
use core::cmp::{max, Ordering};
use core::iter;
use core::marker::PhantomData;
use core::mem;
use core::ptr::{self, NonNull};

use alloc::alloc::AllocError;

use crate::chunk::{
    dealloc_chunk_list, dealloc_chunks_until_stop, ChunkFooter, ChunkIter, ChunkRawIter,
    NewChunkMemoryDetails, CHUNK_ALIGN, DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER, EMPTY_CHUNK,
    FOOTER_SIZE, OVERHEAD, TYPICAL_PAGE_SIZE,
};
use crate::utils::{
    dangling_for_align, is_pointer_aligned_to, layout_from_size_align, oom, round_down_to,
    round_mut_ptr_down_to, round_mut_ptr_up_to_unchecked, round_up_to, round_up_to_unchecked,
};
use crate::BumpBuilder;
#[cfg(feature = "emplace")]
use crate::{Emplace, EmplaceSlice, EmplaceStr};

/// An arena to bump allocate into.
///
/// ## `Allocator` API
///
/// `Bump` implements the standard library's [`Allocator`] API, so you can use
/// it with allocator-parameterized types like [`Vec`][alloc::vec::Vec] and
/// [`Box`][alloc::boxed::Box]:
///
/// ```
/// use bumpalo::Bump;
/// use std::{boxed::Box, vec::Vec};
///
/// // Create a new bump arena.
/// let bump = Bump::new();
///
/// // Allocate a single value into the arena with `Box`.
/// let forty_two = Box::new_in(42, &bump);
/// assert_eq!(*forty_two, 42);
///
/// // Create a `Vec` whose elements are allocated within the bump arena.
/// let mut v = Vec::new_in(&bump);
/// v.push(0);
/// v.push(1);
/// v.push(2);
/// assert_eq!(&v, &[0, 1, 2]);
/// ```
///
/// ## The `Emplace` API
///
/// When the `emplace` cargo feature is enabled, `Bump` has a number of
/// "emplace" methods that separate allocation from initialization. This is
/// useful in certain edge-cases related to compiler optimizations. For example,
/// `Box::new_in(x, &bump)` is semantically creating `x` on the stack, and then
/// allocating space within `bump` for it, and then moving it into that
/// space. However, the sequence we want is for the space to be allocated in
/// `bump` and then for `x` constructed directly in that allocated
/// space. Sometimes the compiler can automatically optimize the original
/// sequence into the desired one for us. But in many cases, it cannot. The
/// "emplace" methods let us make the desired sequencing explicit and
/// subsequently allows the compiler to optimize the code such that it
/// constructs `x` directly inside the allocated space in many more cases.
///
/// ```
/// # #[cfg(feature = "emplace")] {
/// use bumpalo::Bump;
///
/// let bump = Bump::new();
///
/// let x = bump
///     // Pre-allocate space for the value.
///     .emplace()
///     // Write the value into the pre-allocated space.
///     .write(42);
///
/// assert_eq!(*x, 42);
/// # }
/// ```
///
/// Furthermore, the emplace methods play nicer with fallible initialization and
/// `?`-propagation. For example, if you are constructing a slice in a `Bump`
/// but each item's construction is also fallible:
///
/// ```
/// # #[cfg(feature = "emplace")]
/// # fn foo() -> Result<(), ()> {
/// use bumpalo::Bump;
///
/// let bump = Bump::new();
///
/// // Pre-allocate space for a slice in `bump`.
/// let mut place = bump.emplace_slice_with_capacity(10);
/// # let my_fallible_iterator = || Vec::<Result<u32, ()>>::new();
///
/// // Iterate over `Result`s, propagating errors with `?`, and pushing the
/// // items into place.
/// for result in my_fallible_iterator() {
///     let item = result?;
///     place.push(item);
/// }
///
/// // After all the items have been pushed, we can get the initialized slice.
/// let slice = place.finish();
/// # Ok(())
/// # }
/// # #[cfg(feature = "emplace")]
/// # foo().unwrap();
/// ```
///
/// See also each emplace method:
///
/// * [`Bump::emplace`]
/// * [`Bump::emplace_slice`]
/// * [`Bump::emplace_slice_with_capacity`]
/// * [`Bump::emplace_str`]
/// * [`Bump::emplace_str_with_capacity`]
/// * [`Bump::try_emplace`]
/// * [`Bump::try_emplace_slice`]
/// * [`Bump::try_emplace_slice_with_capacity`]
/// * [`Bump::try_emplace_str`]
/// * [`Bump::try_emplace_str_with_capacity`]
///
/// See also the `Emplace*` types, returned from those methods:
///
/// * [`Emplace`]
/// * [`EmplaceSlice`]
/// * [`EmplaceStr`]
///
/// ## `Bump` Allocation Limits
///
/// `bumpalo` supports setting a limit on the maximum bytes of memory that can
/// be allocated for use in a particular `Bump` arena. This limit can be set and
/// removed with [`set_allocation_limit`][Bump::set_allocation_limit].
///
/// The allocation limit is only enforced when allocating new backing chunks for
/// a `Bump`. Updating the allocation limit will not affect existing allocations
/// or any future allocations within the `Bump`'s current chunk.
///
/// ```
/// let bump = bumpalo::Bump::new();
///
/// assert_eq!(bump.allocation_limit(), None);
/// bump.set_allocation_limit(Some(0));
///
/// assert!(std::alloc::Allocator::allocate(
///     &bump,
///     std::alloc::Layout::new::<u8>()
/// )
/// .is_err());
///
/// bump.set_allocation_limit(Some(6));
/// assert_eq!(bump.allocation_limit(), Some(6));
///
/// bump.set_allocation_limit(None);
/// assert_eq!(bump.allocation_limit(), None);
/// ```
#[derive(Debug)]
pub struct Bump<const MIN_ALIGN: usize = 1, A: Allocator = Global> {
    // The current chunk we are bump allocating within.
    pub(crate) current_chunk_footer: Cell<NonNull<ChunkFooter>>,
    pub(crate) allocation_limit: Cell<Option<usize>>,
    pub(crate) allocator: A,
}

/// A raw checkpoint created by `Bump::raw_checkpoint`.
///
/// This can be used to perform a partial reset of a `Bump`
#[derive(Debug, Clone, Copy)]
pub struct RawCheckpoint {
    chunk: NonNull<ChunkFooter>,
    ptr: NonNull<u8>,
}

impl<const MIN_ALIGN: usize> Default for Bump<MIN_ALIGN, Global> {
    fn default() -> Self {
        Bump::builder().min_align::<MIN_ALIGN>().build()
    }
}

impl<const MIN_ALIGN: usize, A: Allocator> Drop for Bump<MIN_ALIGN, A> {
    fn drop(&mut self) {
        unsafe {
            dealloc_chunk_list(&self.allocator, self.current_chunk_footer.get());
        }
    }
}

// `Bump`s are safe to send between threads because nothing aliases its owned
// chunks until you start allocating from it. But by the time you allocate from
// it, the returned references to allocations borrow the `Bump` and therefore
// prevent sending the `Bump` across threads until the borrows end.
unsafe impl<const MIN_ALIGN: usize, A: Allocator + Send> Send for Bump<MIN_ALIGN, A> {}

impl Bump<1, Global> {
    /// Construct a builder for a new arena.
    ///
    /// See also the docs for [`BumpBuilder`].
    ///
    /// ## Example
    ///
    /// ```
    /// extern crate alloc;
    ///
    /// use bumpalo::Bump;
    ///
    /// let bump = Bump::builder()
    ///     // Configure the initial capacity.
    ///     .capacity(1024)
    ///     // Configure the underlying allocator that the chunks we bump-allocate
    ///     // within are allocated from.
    ///     .allocator(alloc::alloc::Global)
    ///     // Build the `Bump` arena!
    ///     .try_build()?;
    /// # Ok::<_, alloc::alloc::AllocError>(())
    /// ```
    #[inline]
    pub fn builder() -> BumpBuilder<Global, 1> {
        BumpBuilder::default()
    }

    /// Construct a new arena to bump allocate into.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// # let _ = bump;
    /// ```
    pub fn new() -> Self {
        Bump::builder().build()
    }

    /// Construct a new arena with the specified byte capacity to bump allocate
    /// into.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::with_capacity(100);
    /// # let _ = bump;
    /// ```
    ///
    /// ## Panics
    ///
    /// Panics if allocating the initial capacity fails. Use a [`BumpBuilder`]
    /// and [`try_build`][BumpBuilder::try_build] to handle initial-capacity
    /// allocation failures.
    pub fn with_capacity(capacity: usize) -> Self {
        Bump::builder().capacity(capacity).build()
    }
}

impl<const MIN_ALIGN: usize, A: Allocator> Bump<MIN_ALIGN, A> {
    /// Get this bump arena's minimum alignment.
    ///
    /// All objects allocated in this arena get aligned to this value.
    ///
    /// ## Example
    ///
    /// ```
    /// use bumpalo::Bump;
    ///
    /// let bump2 = Bump::builder().min_align::<2>().build();
    /// assert_eq!(bump2.min_align(), 2);
    ///
    /// let bump4 = Bump::builder().min_align::<4>().build();
    /// assert_eq!(bump4.min_align(), 4);
    /// ```
    #[inline]
    pub fn min_align(&self) -> usize {
        MIN_ALIGN
    }

    /// The allocation limit for this arena in bytes.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::with_capacity(0);
    ///
    /// assert_eq!(bump.allocation_limit(), None);
    ///
    /// bump.set_allocation_limit(Some(6));
    ///
    /// assert_eq!(bump.allocation_limit(), Some(6));
    ///
    /// bump.set_allocation_limit(None);
    ///
    /// assert_eq!(bump.allocation_limit(), None);
    /// ```
    pub fn allocation_limit(&self) -> Option<usize> {
        self.allocation_limit.get()
    }

    /// Set the allocation limit in bytes for this arena.
    ///
    /// The allocation limit is only enforced when allocating new backing chunks for
    /// a `Bump`. Updating the allocation limit will not affect existing allocations
    /// or any future allocations within the `Bump`'s current chunk.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::with_capacity(0);
    ///
    /// bump.set_allocation_limit(Some(0));
    ///
    /// assert!(std::alloc::Allocator::allocate(
    ///     &bump,
    ///     std::alloc::Layout::new::<u8>()
    /// )
    /// .is_err());
    /// ```
    pub fn set_allocation_limit(&self, limit: Option<usize>) {
        self.allocation_limit.set(limit);
    }

    /// How much headroom an arena has before it hits its allocation
    /// limit.
    fn allocation_limit_remaining(&self) -> Option<usize> {
        self.allocation_limit.get().and_then(|allocation_limit| {
            let allocated_bytes = self.allocated_bytes();
            if allocated_bytes > allocation_limit {
                None
            } else {
                Some(usize::abs_diff(allocation_limit, allocated_bytes))
            }
        })
    }

    /// Whether a request to allocate a new chunk with a given size for a given
    /// requested layout will fit under the allocation limit set on a `Bump`.
    fn chunk_fits_under_limit(
        allocation_limit_remaining: Option<usize>,
        new_chunk_memory_details: NewChunkMemoryDetails,
    ) -> bool {
        allocation_limit_remaining
            .map(|allocation_limit_left| {
                allocation_limit_left >= new_chunk_memory_details.new_size_without_footer
            })
            .unwrap_or(true)
    }

    /// Determine the memory details including final size, alignment and final
    /// size without footer for a new chunk that would be allocated to fulfill
    /// an allocation request.
    pub(crate) fn new_chunk_memory_details(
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

    /// Allocate a new chunk and return its initialized footer.
    ///
    /// If given, `layouts` is a tuple of the current chunk size and the
    /// layout of the allocation request that triggered us to fall back to
    /// allocating a new chunk of memory.
    pub(crate) unsafe fn new_chunk(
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

        // The `ChunkFooter` is at the end of the chunk.
        let footer_ptr = data.as_ptr().add(new_size_without_footer);
        debug_assert_eq!((data.as_ptr() as usize) % align, 0);
        debug_assert_eq!(footer_ptr as usize % CHUNK_ALIGN, 0);
        let footer_ptr = footer_ptr as *mut ChunkFooter;

        // The bump pointer is initialized to the end of the range we will bump
        // out of, rounded down to the minimum alignment. It is the
        // `NewChunkMemoryDetails` constructor's responsibility to ensure that
        // even after this rounding we have enough non-zero capacity in the
        // chunk.
        let ptr = round_mut_ptr_down_to(footer_ptr.cast::<u8>(), MIN_ALIGN);
        debug_assert_eq!(ptr as usize % MIN_ALIGN, 0);
        debug_assert!(
            data.as_ptr() <= ptr,
            "bump pointer {ptr:#p} should still be greater than or equal to the \
             start of the bump chunk {data:#p}"
        );
        debug_assert_eq!(
            (ptr as usize) - (data.as_ptr() as usize),
            new_size_without_footer
        );

        let ptr = Cell::new(NonNull::new_unchecked(ptr));

        // The `allocated_bytes` of a new chunk counts the total size
        // of the chunks, not how much of the chunks are used.
        let allocated_bytes = prev.as_ref().allocated_bytes + new_size_without_footer;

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

        Some(NonNull::new_unchecked(footer_ptr))
    }

    /// Reset this bump allocator.
    ///
    /// Performs mass deallocation on everything allocated in this arena by
    /// resetting the pointer into the underlying chunk of memory to the start
    /// of the chunk.
    ///
    /// If this arena has allocated multiple chunks to bump allocate into, then
    /// the excess chunks are returned to the underlying allocator. Only the
    /// largest chunk is kept, which makes usage patterns like `loop {
    /// do_stuff_and_make_allocs(&bump); bump.reset(); }` self-balancing: after
    /// a couple initial iterations it will reach a steady state and won't
    /// allocate new chunks from the underlying allocator anymore.
    ///
    /// ## Example
    ///
    /// ```
    /// use std::boxed::Box;
    ///
    /// let mut bump = bumpalo::Bump::new();
    ///
    /// // Allocate a bunch of things.
    /// {
    ///     for i in 0..100 {
    ///         Box::leak(Box::new_in(i, &bump));
    ///     }
    /// }
    ///
    /// // Reset the arena.
    /// bump.reset();
    ///
    /// // Allocate some new things in the space previously occupied by the
    /// // original things.
    /// for j in 200..400 {
    ///     Box::leak(Box::new_in(j, &bump));
    /// }
    ///```
    pub fn reset(&mut self) {
        // Takes `&mut self` so `self` must be unique and there can't be any
        // borrows active that would get invalidated by resetting.
        unsafe {
            if self.current_chunk_footer.get().as_ref().is_empty() {
                return;
            }

            let mut cur_chunk = self.current_chunk_footer.get();

            // Deallocate all chunks except the current one
            let prev_chunk = cur_chunk.as_ref().prev.replace(EMPTY_CHUNK.get());
            dealloc_chunk_list(&self.allocator, prev_chunk);

            // Reset the bump finger to the end of the chunk.
            debug_assert!(
                is_pointer_aligned_to(cur_chunk.as_ptr(), MIN_ALIGN),
                "bump pointer {cur_chunk:#p} should be aligned to the minimum alignment of {MIN_ALIGN:#x}"
            );
            cur_chunk.as_ref().ptr.set(cur_chunk.cast());

            // Reset the allocated size of the chunk.
            cur_chunk.as_mut().allocated_bytes = cur_chunk.as_ref().layout.size() - FOOTER_SIZE;

            debug_assert!(
                self.current_chunk_footer
                    .get()
                    .as_ref()
                    .prev
                    .get()
                    .as_ref()
                    .is_empty(),
                "We should only have a single chunk"
            );
            debug_assert_eq!(
                self.current_chunk_footer.get().as_ref().ptr.get(),
                self.current_chunk_footer.get().cast(),
                "Our chunk's bump finger should be reset to the start of its allocation"
            );
        }
    }

    /// Get a raw checkpoint that snapshots the current state of this `Bump`.
    ///
    /// See [`Bump::reset_to_raw_checkpoint`] for details.
    pub fn raw_checkpoint(&self) -> RawCheckpoint {
        let chunk = self.current_chunk_footer.get();
        let chunk_ref = unsafe { chunk.as_ref() };

        RawCheckpoint {
            chunk,
            ptr: chunk_ref.ptr.get(),
        }
    }

    /// Reset this allocator to the state captured in a `RawCheckpoint`.
    ///
    /// This will deallocate any new chunks that have been allocated since the
    /// checkpoint was taken, and reset the bump pointer to its position at the
    /// time the checkpoint was taken.
    ///
    /// # Safety
    ///
    /// The checkpoint must be associated with this `Bump`.
    ///
    /// Resetting to this checkpoint invalidates all other checkpoints taken
    /// after this one. Calling the `Bump::reset` method invalidates all
    /// checkpoints that have been created. This checkpoint must not have been
    /// invalidated.
    ///
    /// All allocations made after this checkpoint's creation are invalidated
    /// and logically deallocated. Accessing them again is a use-after-free
    /// bug. NB: This includes allocations originally made before this
    /// checkpoint's creation, but then reallocated, grown, or shrunken after
    /// this checkpoint's creation.
    ///
    /// ## Example
    ///
    /// ```
    /// use std::boxed::Box;
    /// let bump = bumpalo::Bump::new();
    ///
    /// let before_a = bump.raw_checkpoint();
    /// let a = Box::leak(Box::new_in('a', &bump));
    ///
    /// assert_eq!(*a, 'a'); // okay
    ///
    /// {
    ///     let before_b = bump.raw_checkpoint();
    ///     let b = Box::leak(Box::new_in('b', &bump));
    ///
    ///     assert_eq!(*a, 'a'); // okay
    ///     assert_eq!(*b, 'b'); // okay
    ///
    ///     {
    ///         let before_c = bump.raw_checkpoint();
    ///         let c = Box::leak(Box::new_in('c', &bump));
    ///
    ///         assert_eq!(*a, 'a'); // okay
    ///         assert_eq!(*b, 'b'); // okay
    ///         assert_eq!(*c, 'c'); // okay
    ///
    ///         unsafe {
    ///             bump.reset_to_raw_checkpoint(before_c);
    ///         }
    ///
    ///         assert_eq!(*a, 'a'); // still okay
    ///         assert_eq!(*b, 'b'); // still okay
    ///
    ///         // Not okay! This would be a use-after-free bug!
    ///         //
    ///         //     assert_eq!(*c, 'c');
    ///     }
    ///
    ///     unsafe {
    ///         bump.reset_to_raw_checkpoint(before_b);
    ///     }
    ///
    ///     assert_eq!(*a, 'a'); // still okay
    ///
    ///     // Not okay! This would be a use-after-free bug!
    ///     //
    ///     //     assert_eq!(*b, 'b');
    /// }
    ///
    /// unsafe {
    ///     bump.reset_to_raw_checkpoint(before_a);
    /// }
    ///
    /// // Not okay! This would be a use-after-free bug!
    /// //
    /// //     assert_eq!(*a, 'a');
    /// ```
    pub unsafe fn reset_to_raw_checkpoint(&self, checkpoint: RawCheckpoint) {
        let mut cur_chunk = self.current_chunk_footer.get();

        // We have never allocated a chunk, so there is nothing to reset, and
        // we must not write to the shared `EMPTY_CHUNK`.
        if cur_chunk.as_ref().is_empty() {
            debug_assert_eq!(checkpoint.chunk, cur_chunk);
            return;
        }

        if checkpoint.chunk == cur_chunk {
            debug_assert!(
                is_pointer_aligned_to(checkpoint.ptr.as_ptr(), MIN_ALIGN),
                "checkpoint ptr is not aligned to bump's alignment"
            );

            // Checkpoint pointer must be aligned and within the current chunk
            // bounds.
            debug_assert!(
                checkpoint.ptr.as_ptr() >= cur_chunk.as_ref().data.as_ptr(),
                "checkpoint pointer {:#p} should be greater than or equal to chunk pointer {:#p}",
                checkpoint.ptr.as_ptr(),
                cur_chunk.as_ref().data.as_ptr()
            );
            debug_assert!(
                checkpoint.ptr.as_ptr() <= cur_chunk.cast::<u8>().as_ptr(),
                "checkpoint pointer {:#p} should be less than or equal to footer pointer {:#p}",
                checkpoint.ptr.as_ptr(),
                self.current_chunk_footer.get().cast::<u8>().as_ptr()
            );
            debug_assert!(
                is_pointer_aligned_to(checkpoint.ptr.as_ptr(), MIN_ALIGN),
                "checkpoint pointer {:#p} should be aligned to the minimum alignment of {MIN_ALIGN:#x}",
                checkpoint.ptr.as_ptr()
            );

            // Re-alloc edge case means that the current pointer may be greater
            // than that of the checkpoint, so reset to whichever one is
            // greater.
            cur_chunk
                .as_ref()
                .ptr
                .set(max(checkpoint.ptr, cur_chunk.as_ref().ptr.get()));
        } else {
            // Replace the previous chunk pointer with the one in the
            // checkpoint.
            let prev_chunk = cur_chunk.as_ref().prev.replace(checkpoint.chunk);

            // Drop any chunks that were in between the checkpoint and current
            // chunk.
            dealloc_chunks_until_stop(&self.allocator, prev_chunk, checkpoint.chunk);

            // Reset the current chunk's bump finger to the end of the chunk,
            // i.e. the start of the chunk footer.
            cur_chunk.as_ref().ptr.set(cur_chunk.cast());

            // Recalculate allocated bytes for the current chunk in case there
            // were chunks freed.
            cur_chunk.as_mut().allocated_bytes = cur_chunk.as_ref().layout.size() - FOOTER_SIZE
                + cur_chunk.as_mut().prev.get().as_ref().allocated_bytes;

            debug_assert_eq!(
                self.current_chunk_footer.get().as_ref().ptr.get(),
                self.current_chunk_footer.get().cast(),
                "current chunk should be reset to the end of its allocation"
            );
        }
    }

    /// Allocate space for a `T` and return an [`Emplace`] builder.
    ///
    /// The returned builder lets you initialize the value in place. If
    /// the builder is dropped without being finalized, its allocation is
    /// deallocated when possible.
    ///
    /// ## Panics
    ///
    /// Panics if reserving space for `T` fails.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let x = bump.emplace().write(42u64);
    /// assert_eq!(*x, 42);
    /// ```
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn emplace<T>(&self) -> Emplace<'_, T, MIN_ALIGN, A> {
        self.try_emplace().unwrap_or_else(|_| oom())
    }

    /// Try to allocate space for a `T` and return an [`Emplace`] builder.
    ///
    /// ## Errors
    ///
    /// Returns an error if reserving space for `T` fails.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let x = bump.try_emplace::<u64>()?.write(42);
    /// assert_eq!(*x, 42);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn try_emplace<T>(&self) -> Result<Emplace<'_, T, MIN_ALIGN, A>, AllocError> {
        Emplace::new(self)
    }

    /// Allocate space for a `[T]` slice and return an [`EmplaceSlice`]
    /// builder.
    ///
    /// Starts with a small default capacity. Use
    /// [`emplace_slice_with_capacity`](Bump::emplace_slice_with_capacity) to
    /// pre-size the allocation when the final length is known.
    ///
    /// ## Panics
    ///
    /// Panics if the initial allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.push(1);
    /// place.push(2);
    /// let s = place.finish();
    /// assert_eq!(&*s, &[1, 2]);
    /// ```
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn emplace_slice<T>(&self) -> EmplaceSlice<'_, T, MIN_ALIGN, A> {
        self.try_emplace_slice().unwrap_or_else(|_| oom())
    }

    /// Try to allocate space for a `[T]` slice and return an
    /// [`EmplaceSlice`] builder.
    ///
    /// ## Errors
    ///
    /// Returns an error if the initial allocation fails.
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn try_emplace_slice<T>(&self) -> Result<EmplaceSlice<'_, T, MIN_ALIGN, A>, AllocError> {
        self.try_emplace_slice_with_capacity(1)
    }

    /// Allocate space for a `[T]` slice with the given `capacity` and return
    /// an [`EmplaceSlice`] builder.
    ///
    /// ## Panics
    ///
    /// Panics if the allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let data = [1u8, 2, 3];
    /// let s = bump.emplace_slice_with_capacity(data.len()).clone_slice(&data);
    /// assert_eq!(&*s, &[1, 2, 3]);
    /// ```
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn emplace_slice_with_capacity<T>(
        &self,
        capacity: usize,
    ) -> EmplaceSlice<'_, T, MIN_ALIGN, A> {
        self.try_emplace_slice_with_capacity(capacity)
            .unwrap_or_else(|_| oom())
    }

    /// Try to allocate space for a `[T]` slice with the given `capacity` and
    /// return an [`EmplaceSlice`] builder.
    ///
    /// ## Errors
    ///
    /// Returns an error if the allocation fails.
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn try_emplace_slice_with_capacity<T>(
        &self,
        capacity: usize,
    ) -> Result<EmplaceSlice<'_, T, MIN_ALIGN, A>, AllocError> {
        EmplaceSlice::new(self, capacity)
    }

    /// Allocate space for a string and return an [`EmplaceStr`] builder.
    ///
    /// ## Panics
    ///
    /// Panics if the initial allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_str();
    /// place.push_str("hello");
    /// let s = place.finish();
    /// assert_eq!(&*s, "hello");
    /// ```
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn emplace_str(&self) -> EmplaceStr<'_, MIN_ALIGN, A> {
        self.try_emplace_str().unwrap_or_else(|_| oom())
    }

    /// Try to allocate space for a string and return an [`EmplaceStr`]
    /// builder.
    ///
    /// ## Errors
    ///
    /// Returns an error if the initial allocation fails.
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn try_emplace_str(&self) -> Result<EmplaceStr<'_, MIN_ALIGN, A>, AllocError> {
        EmplaceStr::new(self, 1)
    }

    /// Allocate space for a string with the given byte `capacity` and return
    /// an [`EmplaceStr`] builder.
    ///
    /// ## Panics
    ///
    /// Panics if the allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let s = bump.emplace_str_with_capacity(5).write_str("hello");
    /// assert_eq!(&*s, "hello");
    /// ```
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn emplace_str_with_capacity(&self, capacity: usize) -> EmplaceStr<'_, MIN_ALIGN, A> {
        self.try_emplace_str_with_capacity(capacity)
            .unwrap_or_else(|_| oom())
    }

    /// Try to allocate space for a string with the given byte `capacity` and
    /// return an [`EmplaceStr`] builder.
    ///
    /// ## Errors
    ///
    /// Returns an error if the allocation fails.
    #[inline(always)]
    #[cfg(feature = "emplace")]
    pub fn try_emplace_str_with_capacity(
        &self,
        capacity: usize,
    ) -> Result<EmplaceStr<'_, MIN_ALIGN, A>, AllocError> {
        EmplaceStr::new(self, capacity)
    }

    #[inline(always)]
    fn try_alloc_layout_fast(&self, layout: Layout) -> Option<NonNull<u8>> {
        // ZSTs must not touch the footer: the current chunk may be the shared
        // `EMPTY_CHUNK`, and writing to it would race with other threads.
        if layout.size() == 0 {
            return Some(dangling_for_align(layout.align().max(MIN_ALIGN)));
        }

        unsafe {
            let footer_ptr = self.current_chunk_footer.get();
            let footer = footer_ptr.as_ref();

            let ptr = footer.ptr.get().as_ptr();
            let start = footer.data.as_ptr();
            debug_assert!(
                start <= ptr,
                "start pointer {start:#p} should be less than or equal to bump pointer {ptr:#p}"
            );
            debug_assert!(
                ptr <= footer_ptr.cast::<u8>().as_ptr(),
                "bump pointer {ptr:#p} should be less than or equal to footer pointer {footer_ptr:#p}"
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

                    let capacity = (ptr as usize) - (start as usize);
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
                    let aligned_size = round_up_to_unchecked(layout.size(), layout.align());

                    let capacity = (ptr as usize) - (start as usize);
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
                    let aligned_size = round_up_to_unchecked(layout.size(), layout.align());

                    let aligned_ptr = round_mut_ptr_down_to(ptr, layout.align());
                    let capacity = (aligned_ptr as usize).wrapping_sub(start as usize);
                    if aligned_ptr < start || aligned_size > capacity {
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
                start <= aligned_ptr && aligned_ptr <= ptr,
                "pointer {aligned_ptr:#p} should be in range {start:#p}..{ptr:#p}"
            );

            debug_assert!(!aligned_ptr.is_null());
            let aligned_ptr = NonNull::new_unchecked(aligned_ptr);

            footer.ptr.set(aligned_ptr);
            Some(aligned_ptr)
        }
    }

    /// Gets the remaining capacity in the current chunk (in bytes).
    ///
    /// ## Example
    ///
    /// ```
    /// use bumpalo::Bump;
    ///
    /// let bump = Bump::builder().capacity(100).build();
    ///
    /// let capacity = bump.chunk_capacity();
    /// assert!(capacity >= 100);
    /// ```
    pub fn chunk_capacity(&self) -> usize {
        let current_footer = self.current_chunk_footer.get();
        let current_footer = unsafe { current_footer.as_ref() };

        current_footer.ptr.get().as_ptr() as usize - current_footer.data.as_ptr() as usize
    }

    /// Slow path allocation for when we need to allocate a new chunk from the
    /// parent bump set because there isn't enough room in our current chunk.
    #[inline(never)]
    #[cold]
    fn alloc_layout_slow(&self, layout: Layout) -> Option<NonNull<u8>> {
        unsafe {
            let allocation_limit_remaining = self.allocation_limit_remaining();

            let current_footer = self.current_chunk_footer.get();
            let current_layout = current_footer.as_ref().layout;

            // By default, we want our new chunk to be about twice as big
            // as the previous chunk. If the global allocator refuses it,
            // we try to divide it by half until it works or the requested
            // size is smaller than the default footer size.
            let min_new_chunk_size = layout.size().max(DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER);
            let mut base_size = (current_layout.size() - FOOTER_SIZE)
                .checked_mul(2)?
                .max(min_new_chunk_size);
            let chunk_memory_details = iter::from_fn(|| {
                let bypass_min_chunk_size_for_small_limits = matches!(self.allocation_limit(), Some(limit) if layout.size() < limit
                            && base_size >= layout.size()
                            && limit < DEFAULT_CHUNK_SIZE_WITHOUT_FOOTER
                            && self.allocated_bytes() == 0);

                if base_size >= min_new_chunk_size || bypass_min_chunk_size_for_small_limits {
                    let size = base_size;
                    base_size /= 2;
                    Self::new_chunk_memory_details(Some(size), layout)
                } else {
                    None
                }
            });

            let new_footer = chunk_memory_details
                .filter_map(|chunk_memory_details| {
                    if Self::chunk_fits_under_limit(
                        allocation_limit_remaining,
                        chunk_memory_details,
                    ) {
                        Self::new_chunk(
                            chunk_memory_details,
                            layout,
                            current_footer,
                            &self.allocator,
                        )
                    } else {
                        None
                    }
                })
                .next()?;

            debug_assert_eq!(
                new_footer.as_ref().data.as_ptr() as usize % layout.align(),
                0
            );

            // Set the new chunk as our new current chunk.
            self.current_chunk_footer.set(new_footer);

            // And then we can rely on `try_alloc_layout_fast` to allocate
            // space within this chunk.
            let ptr = self.try_alloc_layout_fast(layout);
            debug_assert!(ptr.is_some());
            ptr
        }
    }

    /// Returns an iterator over each chunk of allocated memory that
    /// this arena has bump allocated into.
    ///
    /// The chunks are returned ordered by allocation time, with the most
    /// recently allocated chunk being returned first, and the least recently
    /// allocated chunk being returned last.
    ///
    /// The values inside each chunk are also ordered by allocation time, with
    /// the most recent allocation being earlier in the slice, and the least
    /// recent allocation being towards the end of the slice.
    ///
    /// ## Safety
    ///
    /// Because this method takes `&mut self`, we know that the bump arena
    /// reference is unique and therefore there aren't any active references to
    /// any of the objects we've allocated in it either. This potential aliasing
    /// of exclusive references is one common footgun for unsafe code that we
    /// don't need to worry about here.
    ///
    /// However, there could be regions of uninitialized memory used as padding
    /// between allocations, which is why this iterator has items of type
    /// `[MaybeUninit<u8>]`, instead of simply `[u8]`.
    ///
    /// The only way to guarantee that there is no padding between allocations
    /// or within allocated objects is if all of these properties hold:
    ///
    /// 1. Every object allocated in this arena has the same alignment,
    ///    and that alignment is at most 16.
    /// 2. Every object's size is a multiple of its alignment.
    /// 3. None of the objects allocated in this arena contain any internal
    ///    padding.
    ///
    /// If you want to use this `iter_allocated_chunks` method, it is *your*
    /// responsibility to ensure that these properties hold before calling
    /// `MaybeUninit::assume_init` or otherwise reading the returned values.
    ///
    /// Finally, you must also ensure that any values allocated into the bump
    /// arena have not had their `Drop` implementations called on them,
    /// e.g. after dropping an [`alloc::boxed::Box<T>`](https://doc.rust-lang.org/alloc/boxed/struct.Box.html).
    ///
    /// ## Example
    ///
    /// ```
    /// use std::boxed::Box;
    /// let mut bump = bumpalo::Bump::new();
    ///
    /// // Allocate a bunch of `i32`s in this bump arena, potentially causing
    /// // additional memory chunks to be reserved.
    /// for i in 0..10000 {
    ///     Box::leak(Box::new_in(i, &bump));
    /// }
    ///
    /// // Iterate over each chunk we've bump allocated into. This is safe
    /// // because we have only allocated `i32`s in this arena, which fulfills
    /// // the above requirements.
    /// for ch in bump.iter_allocated_chunks() {
    ///     println!("Used a chunk that is {} bytes long", ch.len());
    ///     println!("The first byte is {:?}", unsafe {
    ///         ch[0].assume_init()
    ///     });
    /// }
    ///
    /// // Within a chunk, allocations are ordered from most recent to least
    /// // recent. If we allocated 'a', then 'b', then 'c', when we iterate
    /// // through the chunk's data, we get them in the order 'c', then 'b',
    /// // then 'a'.
    ///
    /// bump.reset();
    /// Box::leak(Box::new_in(b'a', &bump));
    /// Box::leak(Box::new_in(b'b', &bump));
    /// Box::leak(Box::new_in(b'c', &bump));
    ///
    /// assert_eq!(bump.iter_allocated_chunks().count(), 1);
    /// let chunk = bump.iter_allocated_chunks().nth(0).unwrap();
    /// assert_eq!(chunk.len(), 3);
    ///
    /// // Safe because we've only allocated `u8`s in this arena, which
    /// // fulfills the above requirements.
    /// unsafe {
    ///     assert_eq!(chunk[0].assume_init(), b'c');
    ///     assert_eq!(chunk[1].assume_init(), b'b');
    ///     assert_eq!(chunk[2].assume_init(), b'a');
    /// }
    /// ```
    pub fn iter_allocated_chunks(&mut self) -> ChunkIter<'_, MIN_ALIGN> {
        // Safety: Ensured by mutable borrow of `self`.
        let raw = unsafe { self.iter_allocated_chunks_raw() };
        ChunkIter {
            raw,
            bump: PhantomData,
        }
    }

    /// Returns an iterator over raw pointers to chunks of allocated memory that
    /// this arena has bump allocated into.
    ///
    /// This is an unsafe version of [`iter_allocated_chunks()`](Bump::iter_allocated_chunks),
    /// with the caller responsible for safe usage of the returned pointers as
    /// well as ensuring that the iterator is not invalidated by new
    /// allocations.
    ///
    /// ## Safety
    ///
    /// Allocations from this arena must not be performed while the returned
    /// iterator is alive. If reading the chunk data (or casting to a reference)
    /// the caller must ensure that there exist no mutable references to
    /// previously allocated data.
    ///
    /// In addition, all of the caveats when reading the chunk data from
    /// [`iter_allocated_chunks()`](Bump::iter_allocated_chunks) still apply.
    pub unsafe fn iter_allocated_chunks_raw(&self) -> ChunkRawIter<'_, MIN_ALIGN> {
        ChunkRawIter {
            footer: self.current_chunk_footer.get(),
            bump: PhantomData,
        }
    }

    /// Calculates the number of bytes currently allocated across all chunks in
    /// this bump arena.
    ///
    /// If you allocate types of different alignments or types with
    /// larger-than-typical alignment in the same arena, some padding
    /// bytes might get allocated in the bump arena. Note that those padding
    /// bytes will add to this method's resulting sum, so you cannot rely
    /// on it only counting the sum of the sizes of the things
    /// you've allocated in the arena.
    ///
    /// The allocated bytes do not include the size of bumpalo's metadata,
    /// so the amount of memory requested from the Rust allocator is higher
    /// than the returned value.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// use std::boxed::Box;
    /// let _x = Box::new_in([0u32; 5], &bump);
    /// let bytes = bump.allocated_bytes();
    /// assert!(bytes >= core::mem::size_of::<u32>() * 5);
    /// ```
    pub fn allocated_bytes(&self) -> usize {
        let footer = self.current_chunk_footer.get();

        unsafe { footer.as_ref().allocated_bytes }
    }

    /// Calculates the number of bytes requested from the Rust allocator for this `Bump`.
    ///
    /// This number is equal to the [`allocated_bytes()`](Self::allocated_bytes) plus
    /// the size of the bump metadata.
    pub fn allocated_bytes_including_metadata(&self) -> usize {
        let metadata_size =
            unsafe { self.iter_allocated_chunks_raw().count() * mem::size_of::<ChunkFooter>() };
        self.allocated_bytes() + metadata_size
    }

    #[inline]
    fn is_last_allocation(&self, ptr: NonNull<u8>) -> bool {
        unsafe {
            let footer = self.current_chunk_footer.get();
            let footer = footer.as_ref();
            footer.ptr.get() == ptr
        }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: NonNull<u8>, layout: Layout) {
        // If the pointer is the last allocation we made, we can reuse the bytes,
        // otherwise they are simply leaked -- at least until somebody calls reset().
        if self.is_last_allocation(ptr) {
            let ptr = self.current_chunk_footer.get().as_ref().ptr.get();
            let ptr = ptr.as_ptr().add(layout.size());

            let ptr = round_mut_ptr_up_to_unchecked(ptr, MIN_ALIGN);
            debug_assert!(
                is_pointer_aligned_to(ptr, MIN_ALIGN),
                "bump pointer {ptr:#p} should be aligned to the minimum alignment of {MIN_ALIGN:#x}"
            );
            let ptr = NonNull::new_unchecked(ptr);
            self.current_chunk_footer.get().as_ref().ptr.set(ptr);
        }
    }

    #[inline]
    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<u8>, AllocError> {
        // If the new layout demands greater alignment than the old layout has,
        // then either
        //
        // 1. the pointer happens to satisfy the new layout's alignment, so we
        //    got lucky and can return the pointer as-is, or
        //
        // 2. the pointer is not aligned to the new layout's demanded alignment,
        //    and we are unlucky.
        //
        // In the case of (2), to successfully "shrink" the allocation, we have
        // to allocate a whole new region for the new layout.
        if old_layout.align() < new_layout.align() {
            return if is_pointer_aligned_to(ptr.as_ptr(), new_layout.align()) {
                Ok(ptr)
            } else {
                let new_ptr = self.allocate(new_layout)?.cast();

                // We know that these regions are nonoverlapping because
                // `new_ptr` is a fresh allocation.
                ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr(), new_layout.size());

                Ok(new_ptr)
            };
        }

        debug_assert!(is_pointer_aligned_to(ptr.as_ptr(), new_layout.align()));

        let old_size = old_layout.size();
        let new_size = new_layout.size();

        // This is how much space we would *actually* reclaim while satisfying
        // the requested alignment.
        let delta = round_down_to(old_size - new_size, new_layout.align().max(MIN_ALIGN));

        if self.is_last_allocation(ptr)
                // Only reclaim the excess space (which requires a copy) if it
                // is worth it: we are actually going to recover "enough" space
                // and we can do a non-overlapping copy.
                //
                // We do `(old_size + 1) / 2` so division rounds up rather than
                // down. Consider when:
                //
                //     old_size = 5
                //     new_size = 3
                //
                // If we do not take care to round up, this will result in:
                //
                //     delta = 2
                //     (old_size / 2) = (5 / 2) = 2
                //
                // And the the check will succeed even though we are have
                // overlapping ranges:
                //
                //     |--------old-allocation-------|
                //     |------from-------|
                //                 |-------to--------|
                //     +-----+-----+-----+-----+-----+
                //     |  a  |  b  |  c  |  .  |  .  |
                //     +-----+-----+-----+-----+-----+
                //
                // But we MUST NOT have overlapping ranges because we use
                // `copy_nonoverlapping` below! Therefore, we round the division
                // up to avoid this issue.
                && delta >= (old_size + 1) / 2
        {
            let footer = self.current_chunk_footer.get();
            let footer = footer.as_ref();

            // NB: new_ptr is aligned, because ptr *has to* be aligned, and we
            // made sure delta is aligned.
            let new_ptr = NonNull::new_unchecked(footer.ptr.get().as_ptr().add(delta));
            debug_assert!(
                is_pointer_aligned_to(new_ptr.as_ptr(), MIN_ALIGN),
                "bump pointer {new_ptr:#p} should be aligned to the minimum alignment of {MIN_ALIGN:#x}"
            );
            footer.ptr.set(new_ptr);

            // NB: we know it is non-overlapping because of the size check
            // in the `if` condition.
            ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr(), new_size);

            return Ok(new_ptr);
        }

        // If this wasn't the last allocation, or shrinking wasn't worth it,
        // simply return the old pointer as-is.
        Ok(ptr)
    }

    #[inline]
    unsafe fn grow_internal(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<u8>, AllocError> {
        let old_size = old_layout.size();

        let new_size = new_layout.size();
        let new_size = round_up_to(new_size, MIN_ALIGN).ok_or(AllocError)?;

        let align_is_compatible = old_layout.align() >= new_layout.align();

        // Try to allocate the delta size within this same block so we can reuse
        // the currently allocated space.
        if align_is_compatible && self.is_last_allocation(ptr) {
            let delta = new_size - old_size;

            // If the delta is zero then `ptr` is already satisfactory.
            if delta == 0 {
                return Ok(ptr);
            }

            if let Some(p) =
                self.try_alloc_layout_fast(layout_from_size_align(delta, old_layout.align())?)
            {
                ptr::copy(ptr.as_ptr(), p.as_ptr(), old_size);
                return Ok(p);
            }
        }

        // Fallback: do a fresh allocation and copy the existing data into it.
        let new_ptr = self.allocate(new_layout)?.cast();
        ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr(), old_size);
        Ok(new_ptr)
    }
}

/// This function tests that Bump isn't Sync.
/// ```compile_fail
/// use bumpalo::Bump;
/// fn _requires_sync<T: Sync>(_value: T) {}
/// fn _bump_not_sync(b: Bump) {
///    _requires_sync(b);
/// }
/// ```
#[cfg(doctest)]
fn _doctest_only() {}

unsafe impl<const MIN_ALIGN: usize, A: Allocator> Allocator for Bump<MIN_ALIGN, A> {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = if let Some(p) = self.try_alloc_layout_fast(layout) {
            p
        } else {
            self.alloc_layout_slow(layout).ok_or(AllocError)?
        };
        Ok(unsafe {
            NonNull::new_unchecked(ptr::slice_from_raw_parts_mut(ptr.as_ptr(), layout.size()))
        })
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        Bump::<MIN_ALIGN, A>::dealloc(self, ptr, layout)
    }

    #[inline]
    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        Bump::<MIN_ALIGN, A>::shrink(self, ptr, old_layout, new_layout)
            .map(|p| unsafe {
                NonNull::new_unchecked(ptr::slice_from_raw_parts_mut(p.as_ptr(), new_layout.size()))
            })
            .map_err(|_| AllocError)
    }

    #[inline]
    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        Bump::<MIN_ALIGN, A>::grow_internal(self, ptr, old_layout, new_layout)
            .map(|p| unsafe {
                NonNull::new_unchecked(ptr::slice_from_raw_parts_mut(p.as_ptr(), new_layout.size()))
            })
            .map_err(|_| AllocError)
    }

    #[inline]
    unsafe fn grow_zeroed(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        let new_ptr = self.grow(ptr, old_layout, new_layout)?;

        // Zero the tail of the new allocation (the bytes past the copied old contents).
        // Write through a raw pointer rather than constructing a `&mut [u8]` over the full range,
        // because the tail is uninitialized and `&mut [u8]` spanning uninit bytes is UB.
        // `old_layout.size() <= new_layout.size()` (invariant of `Allocator` trait), so this cannot underflow.
        let tail_len = new_layout.size() - old_layout.size();

        // SAFETY: `new_ptr` covers `new_layout.size()` bytes.
        // `old_layout.size() <= new_layout.size()` (invariant of `Allocator` trait).
        // So `tail_len` bytes starting at offset `old_layout.size()` are in bounds.
        unsafe {
            let dst_ptr = new_ptr.as_ptr().cast::<u8>().add(old_layout.size());
            ptr::write_bytes(dst_ptr, 0, tail_len);
        }

        Ok(new_ptr)
    }
}

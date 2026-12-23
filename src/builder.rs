use crate::chunk::{new_chunk, NewChunkMemoryDetails, CHUNK_ALIGN, EMPTY_CHUNK};
use crate::utils::layout_from_size_align;
use crate::Bump;
use alloc::alloc::{handle_alloc_error, AllocError, Allocator, Global, Layout};
use core::cell::Cell;

/// A builder for constructing a [`Bump`] and configuring its inner allocator,
/// initial capacity, etc.
///
/// Create a new `BumpBuilder` via [`Bump::builder()`].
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
#[derive(Debug)]
pub struct BumpBuilder<A: Allocator = Global, const MIN_ALIGN: usize = 1> {
    allocator: A,
    capacity: usize,
}

impl<A: Allocator + Default, const MIN_ALIGN: usize> Default for BumpBuilder<A, MIN_ALIGN> {
    #[inline]
    fn default() -> Self {
        Self {
            allocator: A::default(),
            capacity: 0,
        }
    }
}

impl<A: Allocator, const MIN_ALIGN: usize> BumpBuilder<A, MIN_ALIGN> {
    /// Set the minimum alignment for the bump arena.
    ///
    /// Must be a power of two.
    ///
    /// # Example
    ///
    /// ```
    /// use bumpalo::Bump;
    ///
    /// let bump = Bump::builder()
    ///     // Use turbofish syntax to provide the minimum alignment.
    ///     .min_align::<{2 * core::mem::size_of::<usize>()}>()
    ///     .build();
    /// ```
    #[inline]
    pub fn min_align<const NEW_MIN_ALIGN: usize>(self) -> BumpBuilder<A, NEW_MIN_ALIGN> {
        assert!(
            NEW_MIN_ALIGN.is_power_of_two(),
            "MIN_ALIGN must be a power of two; found {NEW_MIN_ALIGN}"
        );
        assert!(
            NEW_MIN_ALIGN <= CHUNK_ALIGN,
            "MIN_ALIGN may not be larger than {CHUNK_ALIGN}; found {NEW_MIN_ALIGN}"
        );
        BumpBuilder {
            allocator: self.allocator,
            capacity: self.capacity,
        }
    }

    /// Set the allocator for the bump arena.
    #[inline]
    pub fn allocator<A2: Allocator>(self, allocator: A2) -> BumpBuilder<A2, MIN_ALIGN> {
        BumpBuilder {
            allocator,
            capacity: self.capacity,
        }
    }

    /// Set the initial capacity of the bump arena.
    #[inline]
    pub fn capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity;
        self
    }

    /// Construct a bump arena, ignoring allocation failures.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`handle_alloc_error`] if the initial allocation fails.
    ///
    /// ## Panics
    ///
    /// Panics if constructing a [`Layout`] for the initial allocation fails.
    #[inline]
    pub fn build(self) -> Bump<MIN_ALIGN, A> {
        let capacity = self.capacity;
        self.try_build().unwrap_or_else(|_| {
            handle_alloc_error(Layout::from_size_align(capacity, MIN_ALIGN).unwrap())
        })
    }

    /// Construct a bump arena, or return an allocation error if allocating its
    /// initial capacity fails.
    #[inline]
    pub fn try_build(self) -> Result<Bump<MIN_ALIGN, A>, AllocError> {
        assert!(
            MIN_ALIGN.is_power_of_two(),
            "MIN_ALIGN must be a power of two; found {MIN_ALIGN}"
        );
        assert!(
            MIN_ALIGN <= CHUNK_ALIGN,
            "MIN_ALIGN may not be larger than {CHUNK_ALIGN}; found {MIN_ALIGN}"
        );

        if self.capacity == 0 {
            return Ok(Bump {
                current_chunk_footer: Cell::new(EMPTY_CHUNK.get()),
                allocation_limit: Cell::new(None),
                allocator: self.allocator,
            });
        }

        let layout = layout_from_size_align(self.capacity, MIN_ALIGN)?;
        let chunk_footer = unsafe {
            new_chunk::<MIN_ALIGN, A>(
                NewChunkMemoryDetails::new::<MIN_ALIGN>(None, layout).ok_or(AllocError)?,
                layout,
                EMPTY_CHUNK.get(),
                &self.allocator,
            )
            .ok_or(AllocError)?
        };

        Ok(Bump {
            current_chunk_footer: Cell::new(chunk_footer),
            allocation_limit: Cell::new(None),
            allocator: self.allocator,
        })
    }
}

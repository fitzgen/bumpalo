use crate::utils::layout_size_overflow;
use crate::Bump;
use alloc::alloc::{handle_alloc_error, AllocError};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::alloc::{Allocator, Layout};
use core::fmt;
use core::mem::{self, ManuallyDrop, MaybeUninit};
use core::ptr::{self, NonNull};
use core::slice;
use core::str;

/// An in-place allocation builder for a single value of type `T`.
///
/// Created by [`Bump::emplace`] or [`Bump::try_emplace`].
///
/// Space for `T` is allocated when the `Emplace` is created, and initialization
/// is deferred until you call [`write`](Emplace::write) or
/// [`assume_init`](Emplace::assume_init).
///
/// If the `Emplace` is dropped without being finalized, its box is dropped and
/// the bump allocator deallocates the allocation when possible.
///
/// ## Example
///
/// ```
/// let bump = bumpalo::Bump::new();
/// let x = bump.emplace().write(42u64);
/// assert_eq!(*x, 42);
/// ```
pub struct Emplace<'a, T, const MIN_ALIGN: usize, A: Allocator = alloc::alloc::Global> {
    inner: Box<MaybeUninit<T>, &'a Bump<MIN_ALIGN, A>>,
}

impl<T, const MIN_ALIGN: usize, A: Allocator> fmt::Debug for Emplace<'_, T, MIN_ALIGN, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Emplace")
            .field("ptr", &core::ptr::from_ref(self.as_uninit()))
            .finish()
    }
}

impl<'a, T, const MIN_ALIGN: usize, A: Allocator> Emplace<'a, T, MIN_ALIGN, A> {
    pub(crate) fn new(bump: &'a Bump<MIN_ALIGN, A>) -> Result<Self, AllocError> {
        let ptr = bump.allocate(Layout::new::<T>())?.cast::<u8>();
        // Safety: `ptr` was just allocated with the layout of `T` from `bump`.
        let inner = unsafe { Box::from_raw_in(ptr.cast::<MaybeUninit<T>>().as_ptr(), bump) };
        Ok(Self { inner })
    }

    /// Get a shared reference to the underlying `MaybeUninit<T>`.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let place = bump.emplace::<u64>();
    /// let uninit: &std::mem::MaybeUninit<u64> = place.as_uninit();
    /// drop(place);
    /// ```
    #[inline]
    pub fn as_uninit(&self) -> &MaybeUninit<T> {
        &*self.inner
    }

    /// Get an exclusive reference to the underlying `MaybeUninit<T>`.
    ///
    /// ## Example
    ///
    /// ```
    /// use std::mem::MaybeUninit;
    ///
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace::<u32>();
    /// place.as_uninit_mut().write(99);
    /// let val = unsafe { place.assume_init() };
    /// assert_eq!(*val, 99);
    /// ```
    #[inline]
    pub fn as_uninit_mut(&mut self) -> &mut MaybeUninit<T> {
        &mut *self.inner
    }

    /// Finalize this place, assuming the value has been initialized.
    ///
    /// Returns an owning [`Box`] that uses the bump allocator.
    ///
    /// # Safety
    ///
    /// The caller must have fully initialized the `MaybeUninit<T>` (e.g. via
    /// [`as_uninit_mut`](Emplace::as_uninit_mut)) before calling this method.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace::<u32>();
    /// place.as_uninit_mut().write(42);
    /// let val = unsafe { place.assume_init() };
    /// assert_eq!(*val, 42);
    /// ```
    #[inline]
    pub unsafe fn assume_init(self) -> Box<T, &'a Bump<MIN_ALIGN, A>> {
        unsafe { self.inner.assume_init() }
    }

    /// Finalize this place, returning the allocator-backed
    /// `Box<MaybeUninit<T>, &Bump>` without requiring initialization.
    ///
    /// The caller is responsible for ensuring the memory is properly
    /// initialized before the returned reference is read.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let place = bump.emplace::<u64>();
    /// let mut uninit = place.into_uninit();
    /// uninit.write(123);
    /// let val = unsafe { uninit.assume_init() };
    /// assert_eq!(*val, 123);
    /// ```
    #[inline]
    pub fn into_uninit(self) -> Box<MaybeUninit<T>, &'a Bump<MIN_ALIGN, A>> {
        self.inner
    }

    /// Write a value into this place and return the boxed value.
    ///
    /// The result is an owning [`Box<T, &Bump>`][Box] that drops the inner `T`
    /// value when the box itself is dropped.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let x = bump.emplace().write(42u64);
    /// assert_eq!(*x, 42);
    /// ```
    ///
    /// ## `Drop` Implementations and Cyclic References
    ///
    /// The `T` will be dropped when the `Box` is dropped, same as with any
    /// other `Box`.
    ///
    /// However, this means that you cannot construct reference cycles between
    /// `Box`ed values inside the [`Bump`] arena: if `a` references `b` and `b`
    /// references `a`, then neither can be dropped because the other is still
    /// holding a reference to it.
    ///
    /// If you need cyclic references, you can opt out of dropping the `T` via
    /// [`Box::leak`] to get a reference of the same lifetime as the
    /// `&Bump`. Note that the `T` values' *allocation storage* is not leaked,
    /// and will still be reclaimed when the `Bump` itself is dropped or
    /// [`reset`][Bump::reset].
    ///
    /// For example, you can create a circular linked list with code like this:
    ///
    /// ```
    /// use std::cell::Cell;
    /// use std::boxed::Box;
    ///
    /// struct Node<'a> {
    ///     next: Cell<Option<&'a Node<'a>>>,
    /// }
    ///
    /// let bump = bumpalo::Bump::new();
    ///
    /// // Allocate a linked-list node.
    /// let node = bump.emplace().write(Node {
    ///     next: Cell::new(None),
    /// });
    ///
    /// // Leak it into a reference, opting out of drops.
    /// let node = Box::leak(node);
    ///
    /// // Now the node can safely refer to itself, creating a reference cycle.
    /// node.next.set(Some(node));
    /// assert!(node.next.get().is_some());
    /// ```
    #[inline]
    pub fn write(self, value: T) -> Box<T, &'a Bump<MIN_ALIGN, A>> {
        Box::write(self.inner, value)
    }
}

/// An in-place allocation builder for slices of `T`.
///
/// Created by [`Bump::emplace_slice`], [`Bump::emplace_slice_with_capacity`],
/// or their `try_*` variants.
///
/// Elements can be added incrementally via [`push`][EmplaceSlice::push],
/// [`extend`][EmplaceSlice::extend], and
/// [`extend_from_slice`][EmplaceSlice::extend_from_slice], or all at once via
/// [`clone_slice`][EmplaceSlice::clone_slice] and
/// [`write_iter`][EmplaceSlice::write_iter].
///
/// Finalize with [`finish`][EmplaceSlice::finish] to get the resulting
/// bump-allocated slice. If dropped without finalizing, any pushed elements are
/// dropped and the bump allocator deallocates the allocation when possible.
///
/// ## Example
///
/// ```
/// let bump = bumpalo::Bump::new();
/// let mut place = bump.emplace_slice::<u8>();
/// place.push(1);
/// place.push(2);
/// place.push(3);
/// let slice = place.finish();
/// assert_eq!(&*slice, &[1, 2, 3]);
/// ```
pub struct EmplaceSlice<'a, T, const MIN_ALIGN: usize, A: Allocator = alloc::alloc::Global> {
    bump: &'a Bump<MIN_ALIGN, A>,
    vec: Vec<T, &'a Bump<MIN_ALIGN, A>>,
}

impl<T, const MIN_ALIGN: usize, A: Allocator> fmt::Debug for EmplaceSlice<'_, T, MIN_ALIGN, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmplaceSlice")
            .field("ptr", &self.base_ptr())
            .field("len", &self.vec.len())
            .field("capacity", &self.vec.capacity())
            .finish()
    }
}

impl<'a, T, const MIN_ALIGN: usize, A: Allocator> EmplaceSlice<'a, T, MIN_ALIGN, A>
where
    T: Sized,
{
    pub(crate) fn new(bump: &'a Bump<MIN_ALIGN, A>, capacity: usize) -> Result<Self, AllocError> {
        let (layout, capacity) = if mem::size_of::<T>() == 0 {
            (Layout::new::<T>(), usize::MAX)
        } else {
            (
                Layout::array::<T>(capacity).map_err(|_| AllocError)?,
                capacity,
            )
        };
        let ptr = bump.allocate(layout)?.cast::<u8>();
        Ok(unsafe { Self::from_raw(bump, ptr, capacity) })
    }

    /// # Safety
    ///
    /// `ptr` must be valid for `Layout::array::<T>(capacity)` allocated from
    /// `bump`.
    unsafe fn from_raw(bump: &'a Bump<MIN_ALIGN, A>, ptr: NonNull<u8>, capacity: usize) -> Self {
        Self {
            bump,
            vec: Vec::from_raw_parts_in(ptr.cast().as_ptr(), 0, capacity, bump),
        }
    }

    fn base_ptr(&self) -> *mut T {
        self.vec.as_ptr().cast_mut()
    }

    fn bump(&self) -> &'a Bump<MIN_ALIGN, A> {
        self.bump
    }

    /// Get the full capacity as a shared slice of `MaybeUninit<T>`.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let place = bump.emplace_slice_with_capacity::<u8>(4);
    /// assert!(place.as_uninit().len() >= 4);
    /// drop(place);
    /// ```
    #[inline]
    pub fn as_uninit(&self) -> &[MaybeUninit<T>] {
        unsafe {
            slice::from_raw_parts(
                self.base_ptr().cast::<MaybeUninit<T>>(),
                self.vec.capacity(),
            )
        }
    }

    /// Get the spare capacity as an exclusive slice of `MaybeUninit<T>`.
    ///
    /// The returned slice starts after the initialized elements and has length
    /// `self.capacity() - self.len()`. Use [`as_mut_slice`](Self::as_mut_slice)
    /// to modify initialized elements. Writing spare slots does not change
    /// `self.len()`.
    ///
    /// ## Example
    ///
    /// ```
    /// use std::mem::MaybeUninit;
    ///
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice_with_capacity::<u32>(4);
    /// place.as_uninit_mut()[0] = MaybeUninit::new(42);
    /// drop(place);
    /// ```
    #[inline]
    pub fn as_uninit_mut(&mut self) -> &mut [MaybeUninit<T>] {
        self.vec.spare_capacity_mut()
    }

    /// Finalize this place, assuming all `self.capacity()` elements are
    /// initialized.
    ///
    /// Returns the full allocation as an initialized boxed slice.
    ///
    /// # Safety
    ///
    /// All `self.capacity()` elements must have been written. Elements added
    /// with [`push`](EmplaceSlice::push) and other appending methods are already
    /// initialized. Initialize any remaining elements through
    /// [`as_uninit_mut`](EmplaceSlice::as_uninit_mut), whose indices start after
    /// the initialized prefix.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice_with_capacity::<u8>(2);
    /// place.as_uninit_mut()[0].write(1);
    /// place.as_uninit_mut()[1].write(2);
    /// let s = unsafe { place.assume_init() };
    /// assert_eq!(&*s, &[1, 2]);
    /// ```
    #[inline]
    pub unsafe fn assume_init(mut self) -> Box<[T], &'a Bump<MIN_ALIGN, A>> {
        self.vec.set_len(self.vec.capacity());
        self.vec.into_boxed_slice()
    }

    /// Finalize this place, returning the full capacity as a boxed slice of
    /// `MaybeUninit<T>` without requiring initialization.
    ///
    /// The caller is responsible for ensuring that any positions they read from
    /// the returned slice have been properly initialized.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let place = bump.emplace_slice_with_capacity::<u32>(4);
    /// let uninit = place.into_uninit();
    /// assert!(uninit.len() >= 4);
    /// ```
    #[inline]
    pub fn into_uninit(self) -> Box<[MaybeUninit<T>], &'a Bump<MIN_ALIGN, A>> {
        let bump = self.bump;
        let vec = self.vec;
        let cap = vec.capacity();
        let ptr = vec.as_ptr().cast_mut().cast::<MaybeUninit<T>>();
        mem::forget(vec);

        // Safety: the pointer is valid for `cap` elements of type
        // `MaybeUninit<T>` and was allocated from `bump`.
        unsafe { Box::from_raw_in(ptr::slice_from_raw_parts_mut(ptr, cap), bump) }
    }

    /// Get the element capacity of this `[T]` place.
    ///
    /// This is the number of elements that can be held without reallocating.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let place = bump.emplace_slice_with_capacity::<u8>(4);
    /// assert!(place.capacity() >= 4);
    /// ```
    #[inline]
    pub fn capacity(&self) -> usize {
        self.vec.capacity()
    }

    /// Get the number of initialized elements in this place.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// assert_eq!(place.len(), 0);
    /// place.push(1);
    /// assert_eq!(place.len(), 1);
    /// ```
    #[inline]
    pub fn len(&self) -> usize {
        self.vec.len()
    }

    /// Returns `true` if no elements have been written.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// assert!(place.is_empty());
    /// place.push(1);
    /// assert!(!place.is_empty());
    /// ```
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.vec.is_empty()
    }

    /// Get the initialized elements as a shared slice.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.push(1);
    /// place.push(2);
    /// assert_eq!(place.as_slice(), &[1, 2]);
    /// ```
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        self.vec.as_slice()
    }

    /// Get the initialized elements as an exclusive slice.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.push(10);
    /// place.push(20);
    /// place.as_mut_slice()[0] = 99;
    /// assert_eq!(place.as_slice(), &[99, 20]);
    /// ```
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        self.vec.as_mut_slice()
    }

    /// Finalize this place and return the initialized elements as an owning
    /// bump-allocated boxed slice.
    ///
    /// The allocation is shrunk to fit the initialized elements.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u32>();
    /// place.push(10);
    /// place.push(20);
    /// let boxed = place.finish();
    /// assert_eq!(&*boxed, &[10, 20]);
    /// ```
    ///
    /// ## `Drop` Implementations and Cyclic References
    ///
    /// The elements will be dropped when the `Box` is dropped, same as with
    /// any other `Box`. If the slice contains references into the same bump
    /// arena, use [`Box::leak`] when you need those references to remain valid
    /// for the lifetime of the bump:
    ///
    /// ```
    /// use std::boxed::Box;
    /// use std::cell::Cell;
    ///
    /// struct Node<'a> {
    ///     next: Cell<Option<&'a Node<'a>>>,
    /// }
    ///
    /// let bump = bumpalo::Bump::new();
    /// let node = bump.emplace_slice::<Node>().write_iter([Node {
    ///     next: Cell::new(None),
    /// }]);
    /// let node = Box::leak(node);
    /// node[0].next.set(Some(&node[0]));
    /// assert!(node[0].next.get().is_some());
    /// ```
    #[inline]
    pub fn finish(self) -> Box<[T], &'a Bump<MIN_ALIGN, A>> {
        let mut this = self;
        let len = this.vec.len();
        this.shrink(len);
        this.vec.into_boxed_slice()
    }

    /// Shrink this place to the given new capacity.
    ///
    /// This is a no-op if `new_capacity >= self.capacity()`. The capacity will
    /// never be reduced below `self.len()`.
    ///
    /// If shrinking fails (e.g. because this is not the last allocation), the
    /// allocation is left as-is.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice_with_capacity::<u8>(16);
    /// place.push(1);
    /// place.push(2);
    /// place.shrink(4);
    /// assert!(place.capacity() <= 4);
    /// ```
    #[inline]
    pub fn shrink(&mut self, new_capacity: usize) {
        let _ = self.try_shrink(new_capacity);
    }

    /// Try to shrink this place to the given new capacity.
    ///
    /// This is a no-op if `new_capacity >= self.capacity()`. The capacity will
    /// never be reduced below `self.len()`.
    ///
    /// ## Errors
    ///
    /// Returns an error if the underlying allocation cannot be shrunk.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice_with_capacity::<u8>(16);
    /// place.push(1);
    /// place.try_shrink(4)?;
    /// assert!(place.capacity() <= 4);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_shrink(&mut self, new_capacity: usize) -> Result<(), AllocError> {
        // TODO: replace all this with `Vec::try_shrink_to` once that is stable
        // in our MSRV.

        let capacity = self.vec.capacity();
        let len = self.vec.len();
        if new_capacity >= capacity || mem::size_of::<T>() == 0 {
            return Ok(());
        }

        let new_capacity = new_capacity.max(len);

        let old_layout = Layout::array::<T>(capacity).unwrap();
        let new_layout = Layout::array::<T>(new_capacity).unwrap();

        // First, try to shrink. If it fails, the allocation is left as-is, so
        // we also want to leave the vec as-is.
        let ptr = unsafe { NonNull::new_unchecked(self.base_ptr().cast::<u8>()) };
        let new_ptr = unsafe { self.bump().shrink(ptr, old_layout, new_layout)? };
        let new_ptr = new_ptr.cast::<u8>();

        // Now that the shrinking succeeded, we need to update our vec. We must
        // be careful (e.g. not to run its drop implementation) here, as its
        // pointer is currently stale.
        let bump = self.bump;
        let vec = ManuallyDrop::new(mem::replace(&mut self.vec, Vec::new_in(bump)));
        let len = vec.len();
        self.vec = unsafe {
            Vec::from_raw_parts_in(new_ptr.as_ptr().cast(), len, new_capacity, self.bump())
        };
        Ok(())
    }

    /// Shrink this place's capacity to exactly its length.
    ///
    /// If shrinking fails (e.g. because this is not the last allocation), the
    /// allocation is left as-is.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    ///
    /// let mut place = bump.emplace_slice_with_capacity::<u8>(16);
    /// assert!(place.capacity() >= 16);
    ///
    /// place.push(1);
    /// place.push(2);
    /// place.shrink_to_fit();
    /// assert_eq!(place.capacity(), 2);
    /// ```
    #[inline]
    pub fn shrink_to_fit(&mut self) {
        self.shrink(self.vec.len());
    }

    /// Try to shrink this place's capacity to exactly its length.
    ///
    /// ## Errors
    ///
    /// Returns an error if the underlying allocation cannot be shrunk.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    ///
    /// let mut place = bump.emplace_slice_with_capacity::<u8>(16);
    /// assert!(place.capacity() >= 16);
    ///
    /// place.push(1);
    /// place.try_shrink_to_fit()?;
    /// assert_eq!(place.capacity(), 1);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_shrink_to_fit(&mut self) -> Result<(), AllocError> {
        self.try_shrink(self.vec.len())
    }

    /// Reserve capacity for at least `additional` more elements.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if the allocation cannot be
    /// grown.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.reserve(10);
    /// assert!(place.capacity() >= 10);
    /// ```
    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        self.try_reserve(additional).unwrap_or_else(|_| {
            let requested_len = self
                .vec
                .len()
                .checked_add(additional)
                .unwrap_or_else(|| layout_size_overflow());
            handle_alloc_error(Layout::array::<T>(requested_len).unwrap())
        })
    }

    /// Try to reserve capacity for at least `additional` more elements.
    ///
    /// Delegates to the inner `Vec`'s `try_reserve` implementation.
    ///
    /// ## Errors
    ///
    /// Returns an error if the allocation cannot be grown.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.try_reserve(10)?;
    /// assert!(place.capacity() >= 10);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), AllocError> {
        self.vec.try_reserve(additional).map_err(|_| AllocError)
    }

    /// Reserve capacity for exactly `additional` more elements.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if the allocation cannot be
    /// grown.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.reserve_exact(5);
    /// assert!(place.capacity() >= 5);
    /// ```
    #[inline]
    pub fn reserve_exact(&mut self, additional: usize) {
        self.try_reserve_exact(additional).unwrap_or_else(|_| {
            let requested_len = self
                .vec
                .len()
                .checked_add(additional)
                .unwrap_or_else(|| layout_size_overflow());
            handle_alloc_error(Layout::array::<T>(requested_len).unwrap())
        })
    }

    /// Try to reserve capacity for exactly `additional` more elements.
    ///
    /// ## Errors
    ///
    /// Returns an error if the allocation cannot be grown.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.try_reserve_exact(5)?;
    /// assert!(place.capacity() >= 5);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), AllocError> {
        self.vec
            .try_reserve_exact(additional)
            .map_err(|_| AllocError)
    }

    /// Push an element onto this place, growing if necessary.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if the place is at capacity
    /// and growing the allocation fails.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.push(1);
    /// place.push(2);
    /// assert_eq!(place.as_slice(), &[1, 2]);
    /// ```
    #[inline]
    pub fn push(&mut self, element: T) {
        self.try_push(element).unwrap_or_else(|_| {
            let requested_len = self
                .vec
                .len()
                .checked_add(1)
                .unwrap_or_else(|| layout_size_overflow());
            handle_alloc_error(Layout::array::<T>(requested_len).unwrap())
        })
    }

    /// Try to push an element, growing if necessary.
    ///
    /// Returns `Err(element)` if the place is at capacity and growing fails,
    /// giving back ownership of the element.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// assert!(place.try_push(42).is_ok());
    /// assert_eq!(place.as_slice(), &[42]);
    /// ```
    #[inline]
    pub fn try_push(&mut self, element: T) -> Result<(), T> {
        if self.vec.len() == self.vec.capacity() {
            if self.try_reserve(1).is_err() {
                return Err(element);
            }
        }
        self.vec.push(element);
        Ok(())
    }

    /// Extend this place with elements from an iterator, growing as needed.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if growing the allocation
    /// fails.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.extend(0..5);
    /// assert_eq!(place.as_slice(), &[0, 1, 2, 3, 4]);
    /// ```
    #[inline]
    pub fn extend(&mut self, iter: impl IntoIterator<Item = T>) {
        for element in iter {
            self.push(element);
        }
    }

    /// Try to extend this place with elements from an iterator, growing as
    /// needed.
    ///
    /// ## Errors
    ///
    /// Returns an error if growing the allocation fails. Elements already
    /// pushed before the failure remain in the place.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.try_extend(0..3)?;
    /// assert_eq!(place.as_slice(), &[0, 1, 2]);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_extend(&mut self, iter: impl IntoIterator<Item = T>) -> Result<(), AllocError> {
        let iter = iter.into_iter();
        let (min, max) = iter.size_hint();
        self.try_reserve(max.unwrap_or(min))?;
        for element in iter {
            if self.try_push(element).is_err() {
                return Err(AllocError);
            }
        }
        Ok(())
    }

    /// Extend this place by cloning elements from a slice.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if growing the allocation
    /// fails.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.extend_from_slice(&[1, 2, 3]);
    /// assert_eq!(place.as_slice(), &[1, 2, 3]);
    /// ```
    #[inline]
    pub fn extend_from_slice(&mut self, src: &[T])
    where
        T: Clone,
    {
        self.try_extend_from_slice(src).unwrap_or_else(|_| {
            let requested_len = self
                .vec
                .len()
                .checked_add(src.len())
                .unwrap_or_else(|| layout_size_overflow());
            handle_alloc_error(Layout::array::<T>(requested_len).unwrap())
        })
    }

    /// Try to extend this place by cloning elements from a slice.
    ///
    /// ## Errors
    ///
    /// Returns an error if growing the allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_slice::<u8>();
    /// place.try_extend_from_slice(&[1, 2, 3])?;
    /// assert_eq!(place.as_slice(), &[1, 2, 3]);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_extend_from_slice(&mut self, src: &[T]) -> Result<(), AllocError>
    where
        T: Clone,
    {
        self.try_reserve_exact(src.len())?;
        self.vec.extend_from_slice(src);
        Ok(())
    }

    /// Consume an iterator, push all elements, shrink to fit, and finalize.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if growing the allocation
    /// fails.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let place = bump.emplace_slice::<u8>();
    /// let s = place.write_iter(0..5);
    /// assert_eq!(&*s, &[0, 1, 2, 3, 4]);
    /// ```
    #[inline]
    pub fn write_iter(
        mut self,
        iter: impl IntoIterator<Item = T>,
    ) -> Box<[T], &'a Bump<MIN_ALIGN, A>> {
        self.extend(iter);
        self.finish()
    }

    /// Try to consume an iterator, push all elements, shrink to fit, and
    /// finalize.
    ///
    /// ## Errors
    ///
    /// Returns an error if growing the allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let place = bump.emplace_slice::<u8>();
    /// let s = place.try_write_iter(0..5)?;
    /// assert_eq!(&*s, &[0, 1, 2, 3, 4]);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_write_iter(
        mut self,
        iter: impl IntoIterator<Item = T>,
    ) -> Result<Box<[T], &'a Bump<MIN_ALIGN, A>>, AllocError> {
        self.try_extend(iter)?;
        Ok(self.finish())
    }

    /// Clone a slice into this place, growing if necessary, and finalize.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if growing the allocation
    /// fails.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let data = [1u8, 2, 3];
    /// let s = bump.emplace_slice_with_capacity(data.len()).clone_slice(&data);
    /// assert_eq!(&*s, &[1, 2, 3]);
    /// ```
    #[inline]
    pub fn clone_slice(self, from: &[T]) -> Box<[T], &'a Bump<MIN_ALIGN, A>>
    where
        T: Clone,
    {
        let len = self.vec.len();
        self.try_clone_slice(from).unwrap_or_else(|_| {
            let requested_len = len
                .checked_add(from.len())
                .unwrap_or_else(|| layout_size_overflow());
            handle_alloc_error(Layout::array::<T>(requested_len).unwrap())
        })
    }

    /// Try to clone a slice into this place, growing if necessary, and
    /// finalize.
    ///
    /// ## Errors
    ///
    /// Returns an error if growing the allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let data = [1u8, 2, 3];
    /// let s = bump.emplace_slice_with_capacity(data.len()).try_clone_slice(&data)?;
    /// assert_eq!(&*s, &[1, 2, 3]);
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_clone_slice(
        mut self,
        from: &[T],
    ) -> Result<Box<[T], &'a Bump<MIN_ALIGN, A>>, AllocError>
    where
        T: Clone,
    {
        self.try_reserve_exact(from.len())?;
        self.vec.extend_from_slice(from);
        Ok(self.finish())
    }
}

/// An in-place allocation builder for UTF-8 string slices.
///
/// Created by [`Bump::emplace_str`], [`Bump::emplace_str_with_capacity`], or
/// their `try_*` variants.
///
/// Implements [`core::fmt::Write`] so you can [`write!`][core::fmt::write] and
/// [`writeln!`][core::fmt::writeln] into it.
///
/// ## Example
///
/// ```
/// use core::fmt::Write;
///
/// let bump = bumpalo::Bump::new();
///
/// let mut place = bump.emplace_str();
///
/// let who = "world";
/// write!(&mut place, "hello, {who}!")?;
///
/// let s = place.finish();
/// assert_eq!(&*s, "hello, world!");
/// # Ok::<_, core::fmt::Error>(())
/// ```
#[derive(Debug)]
pub struct EmplaceStr<'a, const MIN_ALIGN: usize, A: Allocator = alloc::alloc::Global> {
    // TODO: When the MSRV's `String` is parameterized over an allocator,
    // replace this with an inner `String<&Bump>`.
    inner: EmplaceSlice<'a, u8, MIN_ALIGN, A>,
}

impl<'a, const MIN_ALIGN: usize, A: Allocator> EmplaceStr<'a, MIN_ALIGN, A> {
    pub(crate) fn new(bump: &'a Bump<MIN_ALIGN, A>, capacity: usize) -> Result<Self, AllocError> {
        Ok(Self {
            inner: EmplaceSlice::new(bump, capacity)?,
        })
    }
}

impl<'a, const MIN_ALIGN: usize, A: Allocator> EmplaceStr<'a, MIN_ALIGN, A> {
    /// Get the number of bytes written into this place thus far.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_str();
    /// assert_eq!(place.len(), 0);
    /// place.push_str("hi");
    /// assert_eq!(place.len(), 2);
    /// ```
    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns `true` if no bytes have been written.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_str();
    /// assert!(place.is_empty());
    /// place.push('a');
    /// assert!(!place.is_empty());
    /// ```
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Get the byte capacity of this string place.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let place = bump.emplace_str_with_capacity(16);
    /// assert!(place.capacity() >= 16);
    /// ```
    #[inline]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    /// View the initialized portion as a string slice.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_str();
    /// place.push_str("hello");
    /// assert_eq!(place.as_str(), "hello");
    /// ```
    #[inline]
    pub fn as_str(&self) -> &str {
        unsafe { str::from_utf8_unchecked(self.inner.as_slice()) }
    }

    /// View the initialized portion as a mutable string slice.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_str();
    /// place.push_str("hello");
    /// place.as_str_mut().make_ascii_uppercase();
    /// assert_eq!(place.as_str(), "HELLO");
    /// ```
    #[inline]
    pub fn as_str_mut(&mut self) -> &mut str {
        unsafe { str::from_utf8_unchecked_mut(self.inner.as_mut_slice()) }
    }

    /// Append a string slice to this place.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if growing the allocation
    /// fails.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    ///
    /// let mut place = bump.emplace_str();
    ///
    /// place.push_str("hello");
    /// assert_eq!(place.as_str(), "hello");
    ///
    /// place.push_str(" world");
    /// assert_eq!(place.as_str(), "hello world");
    /// ```
    #[inline]
    pub fn push_str(&mut self, s: &str) {
        self.try_push_str(s).unwrap_or_else(|_| {
            let requested_len = self
                .len()
                .checked_add(s.len())
                .unwrap_or_else(|| layout_size_overflow());
            handle_alloc_error(Layout::array::<u8>(requested_len).unwrap())
        })
    }

    /// Try to append a string slice to this place.
    ///
    /// ## Errors
    ///
    /// Returns an error if growing the allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    ///
    /// let mut place = bump.emplace_str();
    ///
    /// place.try_push_str("hello")?;
    /// assert_eq!(place.as_str(), "hello");
    ///
    /// place.try_push_str(" world")?;
    /// assert_eq!(place.as_str(), "hello world");
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_push_str(&mut self, s: &str) -> Result<(), AllocError> {
        self.inner.try_extend_from_slice(s.as_bytes())
    }

    /// Append a character to this place.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if growing the allocation
    /// fails.
    ///
    /// ## Panics
    ///
    /// Panics if constructing the allocation [`Layout`] fails or overflows.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_str();
    /// place.push('h');
    /// place.push('i');
    /// assert_eq!(place.as_str(), "hi");
    /// ```
    #[inline]
    pub fn push(&mut self, c: char) {
        self.try_push(c).unwrap_or_else(|_| {
            let requested_len = self
                .len()
                .checked_add(c.len_utf8())
                .unwrap_or_else(|| layout_size_overflow());
            handle_alloc_error(Layout::array::<u8>(requested_len).unwrap())
        })
    }

    /// Try to append a character to this place.
    ///
    /// ## Errors
    ///
    /// Returns an error if growing the allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let mut place = bump.emplace_str();
    /// place.try_push('h')?;
    /// place.try_push('i')?;
    /// assert_eq!(place.as_str(), "hi");
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_push(&mut self, c: char) -> Result<(), AllocError> {
        let mut buf = [0u8; 4];
        let s = c.encode_utf8(&mut buf);
        self.try_push_str(s)
    }

    /// Write a string into this place and finalize.
    ///
    /// ## Allocation Failure
    ///
    /// Calls [`alloc::alloc::handle_alloc_error`] if growing the allocation
    /// fails.
    ///
    /// ## Example
    ///
    /// ```
    /// let bump = bumpalo::Bump::new();
    /// let s = bump.emplace_str_with_capacity(5).write_str("hello");
    /// assert_eq!(&*s, "hello");
    /// ```
    #[inline]
    pub fn write_str(mut self, s: &str) -> Box<str, &'a Bump<MIN_ALIGN, A>> {
        self.push_str(s);
        self.finish()
    }

    /// Try to write a string into this place and finalize.
    ///
    /// ## Errors
    ///
    /// Returns an error if growing the allocation fails.
    ///
    /// ## Example
    ///
    /// ```
    /// # fn foo() -> Result<(), std::alloc::AllocError> {
    /// let bump = bumpalo::Bump::new();
    /// let s = bump.emplace_str_with_capacity(5).try_write_str("hello")?;
    /// assert_eq!(&*s, "hello");
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[inline]
    pub fn try_write_str(
        mut self,
        s: &str,
    ) -> Result<Box<str, &'a Bump<MIN_ALIGN, A>>, AllocError> {
        self.try_push_str(s)?;
        Ok(self.finish())
    }

    /// Finalize this place, returning the initialized portion as a [`Box<str,
    /// &Bump>`][Box].
    ///
    /// The allocation is shrunk to fit.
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
    #[inline]
    pub fn finish(self) -> Box<str, &'a Bump<MIN_ALIGN, A>> {
        let slice = self.inner.finish();
        let (ptr, bump) = Box::into_raw_with_allocator(slice);
        unsafe { Box::from_raw_in(ptr as *mut str, bump) }
    }
}

impl<const MIN_ALIGN: usize, A: Allocator> fmt::Write for EmplaceStr<'_, MIN_ALIGN, A> {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.try_push_str(s).map_err(|_| fmt::Error)
    }
}

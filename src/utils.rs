use alloc::alloc::{AllocError, Layout};
use core::ptr::NonNull;

#[inline]
pub(crate) fn is_pointer_aligned_to<T>(pointer: *mut T, align: usize) -> bool {
    debug_assert!(align.is_power_of_two());

    pointer.addr().is_multiple_of(align)
}

#[inline]
pub(crate) const fn round_up_to(n: usize, divisor: usize) -> Option<usize> {
    debug_assert!(divisor > 0);
    debug_assert!(divisor.is_power_of_two());
    n.checked_next_multiple_of(divisor)
}

/// Like `round_up_to` but turns overflow into undefined behavior rather than
/// returning `None`.
#[inline]
pub(crate) unsafe fn unchecked_next_multiple_of(n: usize, divisor: usize) -> usize {
    match n.checked_next_multiple_of(divisor) {
        Some(x) => x,
        None => {
            debug_assert!(false, "unchecked_next_multiple_of failed");
            core::hint::unreachable_unchecked()
        }
    }
}

#[inline]
pub(crate) fn round_down_to(n: usize, divisor: usize) -> usize {
    debug_assert!(divisor > 0);
    debug_assert!(divisor.is_power_of_two());
    n & !(divisor - 1)
}

/// Same as `round_down_to` but preserves pointer provenance.
#[inline]
pub(crate) fn round_mut_ptr_down_to(ptr: *mut u8, divisor: usize) -> *mut u8 {
    debug_assert!(divisor > 0);
    debug_assert!(divisor.is_power_of_two());
    ptr.wrapping_sub(ptr as usize & (divisor - 1))
}

/// A range of raw byte pointers within one allocation.
///
/// The range is inclusive at both ends. Its methods use integer arithmetic for
/// distances and comparisons; they do not perform pointer arithmetic.
#[derive(Clone, Copy)]
pub(crate) struct NonNullRange {
    start: NonNull<u8>,
    end: NonNull<u8>,
}

impl NonNullRange {
    #[inline]
    pub(crate) fn new(start: NonNull<u8>, end: NonNull<u8>) -> Self {
        debug_assert!(start.as_ptr() <= end.as_ptr());
        Self { start, end }
    }

    #[inline]
    pub(crate) fn contains(self, ptr: NonNull<u8>) -> bool {
        self.start.as_ptr() <= ptr.as_ptr() && ptr.as_ptr() <= self.end.as_ptr()
    }

    #[inline]
    pub(crate) fn distance_from_start(self, ptr: NonNull<u8>) -> usize {
        debug_assert!(self.contains(ptr));
        (ptr.as_ptr() as usize).wrapping_sub(self.start.as_ptr() as usize)
    }

    #[inline]
    pub(crate) fn len(self) -> usize {
        self.distance_from_start(self.end)
    }
}

/// Round a pointer up to the next multiple of `divisor`.
///
/// # Safety
///
/// The rounded pointer must remain within the allocation containing `ptr`.
#[inline]
pub(crate) unsafe fn round_mut_ptr_up_to_unchecked(ptr: *mut u8, divisor: usize) -> *mut u8 {
    debug_assert!(divisor > 0);
    debug_assert!(divisor.is_power_of_two());
    let aligned = unchecked_next_multiple_of(ptr as usize, divisor);
    let delta = aligned - (ptr as usize);
    ptr.add(delta)
}

/// A non-null, well-aligned pointer for zero-sized allocations.
#[inline]
pub(crate) fn dangling_for_align(align: usize) -> NonNull<u8> {
    debug_assert!(align.is_power_of_two());
    Layout::from_size_align(0, align).unwrap().dangling_ptr()
}

#[cold]
#[inline(never)]
pub(crate) fn allocation_size_overflow<T>() -> T {
    panic!("requested allocation size overflowed")
}

#[inline]
pub(crate) fn layout_from_size_align(size: usize, align: usize) -> Result<Layout, AllocError> {
    Layout::from_size_align(size, align).map_err(|_| AllocError)
}

#[inline(never)]
#[cold]
#[cfg(feature = "emplace")]
pub(crate) fn layout_size_overflow() -> ! {
    panic!("layout size overflowed")
}

#![cfg(feature = "allocator_api")]

use crate::check::check;
use bumpalo::Bump;
use mutatis::check::CheckResult;
use mutatis::Mutate;
use std::alloc::{AllocError, Allocator, Layout};
use std::cmp;
use std::ptr;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const MAX_SEQUENCE_OPS: usize = 64;
const MAX_SEQUENCE_STEP: usize = 128;

#[test]
fn stable_allocator_trait_smoke() {
    fn check<A: Allocator>(alloc: A) {
        let small = Layout::from_size_align(4, 1).unwrap();
        let large = Layout::from_size_align(8, 1).unwrap();
        unsafe {
            let first = alloc.allocate(small).unwrap().cast::<u8>();
            ptr::write_bytes(first.as_ptr(), 0x31, 4);
            let grown = alloc.grow(first, small, large).unwrap().cast::<u8>();
            assert_eq!(std::slice::from_raw_parts(grown.as_ptr(), 4), &[0x31; 4]);
            let shrunk = alloc.shrink(grown, large, small).unwrap().cast::<u8>();
            assert_eq!(std::slice::from_raw_parts(shrunk.as_ptr(), 4), &[0x31; 4]);
            alloc.deallocate(shrunk, small);

            let zeroed = alloc.allocate_zeroed(small).unwrap().cast::<u8>();
            assert_eq!(std::slice::from_raw_parts(zeroed.as_ptr(), 4), &[0; 4]);
            let grown = alloc
                .grow_zeroed(zeroed, small, large)
                .unwrap()
                .cast::<u8>();
            assert_eq!(std::slice::from_raw_parts(grown.as_ptr(), 8), &[0; 8]);
            alloc.deallocate(grown, large);
        }
    }

    let bump = Bump::new();
    check(&bump);
    let boxed: std::boxed::Box<u64, &Bump> = std::boxed::Box::new_in(7, &bump);
    assert_eq!(*boxed, 7);
}

#[test]
fn stable_allocator_zero_and_deallocate_paths() {
    let b = Bump::<8>::with_min_align();
    let zero = Layout::from_size_align(0, 64).unwrap();
    let empty = Allocator::allocate(&&b, zero).unwrap().cast::<u8>();
    assert_eq!((empty.as_ptr() as usize) % 64, 0);
    assert_eq!(b.allocated_bytes(), 0);
    unsafe { Allocator::deallocate(&&b, empty, zero) };

    let small = Layout::from_size_align(3, 1).unwrap();
    let older = Allocator::allocate(&&b, small).unwrap().cast::<u8>();
    let newest = Allocator::allocate(&&b, small).unwrap().cast::<u8>();
    let before = b.chunk_capacity();
    unsafe { Allocator::deallocate(&&b, older, small) };
    assert_eq!(b.chunk_capacity(), before);
    unsafe { Allocator::deallocate(&&b, newest, small) };
    assert_eq!(b.chunk_capacity(), before + 8);
}

#[test]
fn stable_allocator_overlap_and_fresh_grow() {
    let b = Bump::<1>::with_min_align_and_capacity(4096);
    let five = Layout::from_size_align(5, 1).unwrap();
    let six = Layout::from_size_align(6, 1).unwrap();
    let old = Allocator::allocate(&&b, five).unwrap().cast::<u8>();
    unsafe {
        ptr::copy_nonoverlapping([1, 2, 3, 4, 5].as_ptr(), old.as_ptr(), 5);
        let grown = Allocator::grow(&&b, old, five, six).unwrap().cast::<u8>();
        assert_eq!(grown.as_ptr().add(1), old.as_ptr());
        assert_eq!(
            std::slice::from_raw_parts(grown.as_ptr(), 5),
            &[1, 2, 3, 4, 5]
        );
        let unchanged = Allocator::grow(&&b, grown, six, six).unwrap().cast::<u8>();
        assert_eq!(unchanged, grown);
        Allocator::deallocate(&&b, unchanged, six);
    }

    let old = Allocator::allocate(&&b, five).unwrap().cast::<u8>();
    let separator = Allocator::allocate(&&b, five).unwrap().cast::<u8>();
    unsafe {
        ptr::write_bytes(old.as_ptr(), 0x5a, 5);
        ptr::write_bytes(separator.as_ptr(), 0x3c, 5);
        let grown = Allocator::grow(&&b, old, five, six).unwrap().cast::<u8>();
        assert_eq!(std::slice::from_raw_parts(grown.as_ptr(), 5), &[0x5a; 5]);
        assert_eq!(
            std::slice::from_raw_parts(separator.as_ptr(), 5),
            &[0x3c; 5]
        );
        Allocator::deallocate(&&b, grown, six);
        Allocator::deallocate(&&b, separator, five);
    }
}

#[test]
fn stable_allocator_shrink_boundaries_and_failure() {
    let b = Bump::with_capacity(4096);
    let five = Layout::from_size_align(5, 1).unwrap();
    let three = Layout::from_size_align(3, 1).unwrap();
    let eight = Layout::from_size_align(8, 1).unwrap();
    let four = Layout::from_size_align(4, 1).unwrap();
    let old = Allocator::allocate(&&b, five).unwrap().cast::<u8>();
    unsafe {
        ptr::write_bytes(old.as_ptr(), 0x31, 5);
        let shrunk = Allocator::shrink(&&b, old, five, three)
            .unwrap()
            .cast::<u8>();
        assert_eq!(shrunk, old);
        assert_eq!(std::slice::from_raw_parts(shrunk.as_ptr(), 3), &[0x31; 3]);
        Allocator::deallocate(&&b, shrunk, three);
    }
    let old = Allocator::allocate(&&b, eight).unwrap().cast::<u8>();
    let before = b.chunk_capacity();
    unsafe {
        ptr::write_bytes(old.as_ptr(), 0x42, 8);
        let shrunk = Allocator::shrink(&&b, old, eight, four)
            .unwrap()
            .cast::<u8>();
        assert_eq!(std::slice::from_raw_parts(shrunk.as_ptr(), 4), &[0x42; 4]);
        assert_eq!(b.chunk_capacity(), before + 4);
        Allocator::deallocate(&&b, shrunk, four);
    }

    let limited = Bump::with_capacity(128);
    let old = Allocator::allocate(&&limited, five).unwrap().cast::<u8>();
    let separator = Allocator::allocate(&&limited, five).unwrap().cast::<u8>();
    unsafe { ptr::write_bytes(old.as_ptr(), 0x5a, 5) };
    let remaining = limited.chunk_capacity();
    limited
        .try_alloc_layout(Layout::from_size_align(remaining, 1).unwrap())
        .unwrap();
    limited.set_allocation_limit(Some(limited.allocated_bytes()));
    assert!(unsafe { Allocator::grow(&&limited, old, five, eight) }.is_err());
    unsafe {
        assert_eq!(std::slice::from_raw_parts(old.as_ptr(), 5), &[0x5a; 5]);
        Allocator::deallocate(&&limited, old, five);
        Allocator::deallocate(&&limited, separator, five);
    }
}

/// Map an arbitrary `x` to a power of 2 that is less than or equal to `max`,
/// but with as little bias as possible (eg rounding `min(x, max)` to the
/// nearest power of 2 is unacceptable because it would majorly bias `max` for
/// small values of `max`).
fn clamp_to_pow2_in_range(x: usize, max: usize) -> usize {
    let log_x = max.ilog2() as usize;
    if log_x == 0 {
        return 1;
    }
    let divisor = usize::MAX / log_x;
    let y = 1_usize << (x / divisor);
    assert!(y.is_power_of_two(), "{y} is not a power of two");
    assert!(y <= max, "{y} is larger than {max}");
    y
}

/// Helper to turn a pair of arbitrary `usize`s into a valid `Layout` of
/// reasonable size for use in our property tests.
pub fn arbitrary_layout(size: usize, align: usize) -> Layout {
    const MAX_ALIGN: usize = 64;
    const MAX_SIZE: usize = 1024;

    let align = clamp_to_pow2_in_range(align, MAX_ALIGN);

    let size = size % (MAX_SIZE + 1);
    let size = size.next_multiple_of(align);

    Layout::from_size_align(size, align).unwrap()
}

fn layout_with_size_align(size: usize, align: usize) -> Layout {
    const MAX_ALIGN: usize = 64;
    const MAX_SIZE: usize = 1024;

    let align = clamp_to_pow2_in_range(align, MAX_ALIGN);
    let size = size.min(MAX_SIZE);
    let size = size.next_multiple_of(align);

    Layout::from_size_align(size.min(MAX_SIZE), align).unwrap()
}

fn shrink_layout_within(old_layout: Layout, size: usize, align: usize) -> Layout {
    let align = clamp_to_pow2_in_range(align, 64);
    let size = size.min(old_layout.size());
    let size = size - (size % align);
    Layout::from_size_align(size, align).unwrap()
}

fn growth_layout_from(old_layout: Layout, delta: usize, align: usize) -> Option<Layout> {
    const MAX_SIZE: usize = 1024;

    if old_layout.size() >= MAX_SIZE {
        return None;
    }

    let requested = old_layout.size() + (delta % MAX_SEQUENCE_STEP) + 1;
    Some(layout_with_size_align(requested, align))
}

#[derive(Clone, Debug, Mutate)]
enum AllocatorSequenceOp {
    Grow { delta: usize, align: usize },
    GrowZeroed { delta: usize, align: usize },
    Shrink { target_size: usize, align: usize },
}

#[derive(Clone, Debug, Default, Mutate)]
struct AllocatorSequence {
    initial_size: usize,
    initial_align: usize,
    ops: Vec<AllocatorSequenceOp>,
}

fn bytes_for_step(step: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| step.wrapping_mul(37).wrapping_add(i) as u8)
        .collect()
}

fn write_prefix(ptr: NonNull<[u8]>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }

    // Safety: `ptr` points to an allocation of at least `bytes.len()` bytes,
    // and the source slice is valid for reads of exactly that many bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.as_ptr().cast::<u8>(), bytes.len());
    }
}

fn read_prefix(ptr: NonNull<[u8]>, len: usize) -> Vec<u8> {
    if len == 0 {
        return Vec::new();
    }

    // Safety: Callers only request prefixes that are within the allocation's
    // length, so this produces a valid shared slice over initialized bytes.
    unsafe { std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), len) }.to_vec()
}

#[derive(Debug)]
struct AllocatorDebug {
    bump: Bump,
    grows: AtomicUsize,
    shrinks: AtomicUsize,
    allocs: AtomicUsize,
    deallocs: AtomicUsize,
}

impl AllocatorDebug {
    fn new(bump: Bump) -> AllocatorDebug {
        AllocatorDebug {
            bump,
            grows: AtomicUsize::new(0),
            shrinks: AtomicUsize::new(0),
            allocs: AtomicUsize::new(0),
            deallocs: AtomicUsize::new(0),
        }
    }
}

unsafe impl Allocator for AllocatorDebug {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocs.fetch_add(1, Relaxed);
        let ref bump = self.bump;
        bump.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        self.deallocs.fetch_add(1, Relaxed);
        let ref bump = self.bump;
        bump.deallocate(ptr, layout)
    }

    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        self.shrinks.fetch_add(1, Relaxed);
        let ref bump = self.bump;
        bump.shrink(ptr, old_layout, new_layout)
    }

    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        self.grows.fetch_add(1, Relaxed);
        let ref bump = self.bump;
        bump.grow(ptr, old_layout, new_layout)
    }
}

#[test]
fn allocator_api_push_a_bunch_of_items() {
    let b = AllocatorDebug::new(Bump::new());
    let mut v = Vec::with_capacity_in(1024, &b);
    assert_eq!(b.allocs.load(Relaxed), 1);

    for x in 0..1024 {
        v.push(x);
    }

    // Ensure we trigger a grow
    assert_eq!(b.grows.load(Relaxed), 0);
    for x in 1024..2048 {
        v.push(x);
    }
    assert_ne!(b.grows.load(Relaxed), 0);

    // Ensure we trigger a shrink
    v.truncate(1024);
    v.shrink_to_fit();
    assert_eq!(b.shrinks.load(Relaxed), 1);

    // Ensure we trigger a deallocation
    assert_eq!(b.deallocs.load(Relaxed), 0);
    drop(v);
    assert_eq!(b.deallocs.load(Relaxed), 1);
}

#[test]
fn allocator_grow_zeroed() {
    // Create a new bump arena.
    let ref bump = Bump::new();

    // Make an initial allocation.
    let first_layout = Layout::from_size_align(4, 4).expect("create a layout");
    let mut p = bump
        .allocate_zeroed(first_layout)
        .expect("allocate a first chunk");
    let allocated = bump.allocated_bytes();
    unsafe { p.as_mut().fill(42) };
    let p = p.cast();

    // Grow the last allocation. This should just reserve a few more bytes
    // within the current chunk, not allocate a whole new memory block within a
    // new chunk.
    let second_layout = Layout::from_size_align(8, 4).expect("create a expanded layout");
    let p = unsafe { bump.grow_zeroed(p, first_layout, second_layout) }
        .expect("should grow_zeroed okay");
    assert!(bump.allocated_bytes() <= allocated * 2);
    assert_eq!(unsafe { p.as_ref() }, [42, 42, 42, 42, 0, 0, 0, 0]);
}

#[test]
fn allocator_grow_align_increase() -> CheckResult<Vec<(usize, usize)>> {
    check().run(|layouts: &Vec<(usize, usize)>| -> Result<(), String> {
        let mut layouts: Vec<_> = layouts
            .iter()
            .copied()
            .map(|(size, align)| arbitrary_layout(size, align))
            .collect();

        layouts.sort_by_key(|l| (l.size(), l.align()));

        let b = AllocatorDebug::new(Bump::new());
        let mut layout_iter = layouts.into_iter();

        if let Some(initial_layout) = layout_iter.next() {
            let mut pointer = b.allocate(initial_layout).unwrap();
            if !is_pointer_aligned_to(pointer, initial_layout.align()) {
                return Err("initial pointer is not aligned to its layout".to_string());
            }

            let mut old_layout = initial_layout;

            for new_layout in layout_iter {
                pointer = unsafe { b.grow(pointer.cast(), old_layout, new_layout).unwrap() };
                if !is_pointer_aligned_to(pointer, new_layout.align()) {
                    return Err("grown pointer is not aligned to its layout".to_string());
                }

                old_layout = new_layout;
            }
        }

        Ok(())
    })
}

#[test]
fn allocator_shrink_align_change() -> CheckResult<Vec<(usize, usize)>> {
    check().run(|layouts: &Vec<(usize, usize)>| -> Result<(), String> {
        let mut layouts: Vec<_> = layouts
            .iter()
            .copied()
            .map(|(size, align)| arbitrary_layout(size, align))
            .collect();

        layouts.sort_by_key(|l| l.size());
        layouts.reverse();

        let b = AllocatorDebug::new(Bump::new());
        let mut layout_iter = layouts.into_iter();

        if let Some(initial_layout) = layout_iter.next() {
            let mut pointer = b.allocate(initial_layout).unwrap();
            assert!(is_pointer_aligned_to(pointer, initial_layout.align()));

            let mut old_layout = initial_layout;

            for new_layout in layout_iter {
                let res = unsafe { b.shrink(pointer.cast(), old_layout, new_layout) };
                if old_layout.align() < new_layout.align() {
                    match res {
                        Ok(p) => assert!(is_pointer_aligned_to(p, new_layout.align())),
                        Err(_) => {}
                    }
                } else {
                    pointer = res.unwrap();
                    assert!(is_pointer_aligned_to(pointer, new_layout.align()));

                    old_layout = new_layout;
                }
            }
        }
        Ok(())
    })
}

#[test]
fn allocator_grow_or_shrink() -> CheckResult<Vec<((usize, usize), (usize, usize))>> {
    check().run(
        |layouts: &Vec<((usize, usize), (usize, usize))>| -> Result<(), String> {
            let layouts =
                layouts
                    .iter()
                    .copied()
                    .map(|((from_size, from_align), (to_size, to_align))| {
                        let from_layout = arbitrary_layout(from_size, from_align);
                        let to_layout = arbitrary_layout(to_size, to_align);
                        (from_layout, to_layout)
                    });

            let b = AllocatorDebug::new(Bump::new());
            for (from_layout, to_layout) in layouts {
                let pointer = b.allocate(from_layout).unwrap();
                assert!(is_pointer_aligned_to(pointer, from_layout.align()));
                let pointer = pointer.cast::<u8>();

                let result = if to_layout.size() <= from_layout.size() {
                    unsafe { b.shrink(pointer, from_layout, to_layout) }
                } else {
                    unsafe { b.grow(pointer, from_layout, to_layout) }
                };

                match result {
                    Ok(new_pointer) => {
                        assert!(is_pointer_aligned_to(new_pointer, to_layout.align()));
                    }
                    // Bumpalo can return allocation errors in various situations,
                    // for example if we try to shrink an allocation but also grow
                    // its alignment in such a way that we cannot satisfy the
                    // requested alignment, and that is okay.
                    Err(_) => continue,
                }
            }
            Ok(())
        },
    )
}

#[test]
fn allocator_transition_sequences_preserve_bytes() -> CheckResult<AllocatorSequence> {
    check().run(|program: &AllocatorSequence| -> Result<(), String> {
        let b = AllocatorDebug::new(Bump::new());
        let mut layout = layout_with_size_align(program.initial_size.max(1), program.initial_align);
        let mut pointer = b.allocate(layout).unwrap();
        let mut model = bytes_for_step(0, layout.size());
        write_prefix(pointer, &model);
        assert!(is_pointer_aligned_to(pointer, layout.align()));

        for (step, op) in program.ops.iter().take(MAX_SEQUENCE_OPS).enumerate() {
            match *op {
                AllocatorSequenceOp::Grow { delta, align } => {
                    let Some(new_layout) = growth_layout_from(layout, delta, align) else {
                        continue;
                    };
                    // Safety: `pointer` is the currently live allocation for `layout`,
                    // and `new_layout` is chosen so its size is at least `layout.size()`.
                    let new_pointer =
                        unsafe { b.grow(pointer.cast(), layout, new_layout) }.unwrap();
                    assert!(is_pointer_aligned_to(new_pointer, new_layout.align()));
                    assert_eq!(read_prefix(new_pointer, model.len()), model);

                    layout = new_layout;
                    pointer = new_pointer;
                    model = bytes_for_step(step + 1, layout.size());
                    write_prefix(pointer, &model);
                }
                AllocatorSequenceOp::GrowZeroed { delta, align } => {
                    let Some(new_layout) = growth_layout_from(layout, delta, align) else {
                        continue;
                    };
                    let old_len = model.len();
                    // Safety: `pointer` is the currently live allocation for `layout`,
                    // and `new_layout` is chosen so its size is at least `layout.size()`.
                    let new_pointer =
                        unsafe { b.grow_zeroed(pointer.cast(), layout, new_layout) }.unwrap();
                    assert!(is_pointer_aligned_to(new_pointer, new_layout.align()));
                    let new_contents = read_prefix(new_pointer, new_layout.size());
                    assert_eq!(&new_contents[..old_len], model.as_slice());
                    assert_eq!(
                        &new_contents[old_len..],
                        vec![0; new_layout.size() - old_len].as_slice()
                    );

                    layout = new_layout;
                    pointer = new_pointer;
                    model = bytes_for_step(step + 1, layout.size());
                    write_prefix(pointer, &model);
                }
                AllocatorSequenceOp::Shrink { target_size, align } => {
                    let new_layout = shrink_layout_within(layout, target_size, align);
                    let preserved_len = cmp::min(model.len(), new_layout.size());
                    let expected_prefix = model[..preserved_len].to_vec();
                    // Safety: `pointer` is the currently live allocation for `layout`,
                    // and `new_layout` is constructed so its size is at most `layout.size()`.
                    let new_pointer =
                        unsafe { b.shrink(pointer.cast(), layout, new_layout) }.unwrap();
                    assert!(is_pointer_aligned_to(new_pointer, new_layout.align()));
                    assert_eq!(read_prefix(new_pointer, preserved_len), expected_prefix);

                    layout = new_layout;
                    pointer = new_pointer;
                    model = bytes_for_step(step + 1, layout.size());
                    write_prefix(pointer, &model);
                }
            }
        }
        Ok(())
    })
}

#[test]
fn allocator_shrink_layout_change() {
    let b = AllocatorDebug::new(Bump::with_capacity(1024));

    let layout_align4 = Layout::from_size_align(1024, 4).unwrap();
    let layout_align16 = Layout::from_size_align(256, 16).unwrap();

    // Allocate a chunk of memory and attempt to shrink it while increasing
    // alignment requirements.
    let p4: NonNull<u8> = b.allocate(layout_align4).unwrap().cast();
    let p16_res = unsafe { b.shrink(p4, layout_align4, layout_align16) };

    // This could either happen to succeed because `p4` already happened to be
    // 16-aligned and could be reused, or `bumpalo` could return an error.
    match p16_res {
        Ok(p16) => assert!(is_pointer_aligned_to(p16, 16)),
        Err(_) => {}
    }
}

fn is_pointer_aligned_to(p: NonNull<[u8]>, align: usize) -> bool {
    debug_assert!(align.is_power_of_two());

    let pointer = p.as_ptr() as *mut u8 as usize;
    let pointer_aligned = pointer & !(align - 1);

    pointer == pointer_aligned
}

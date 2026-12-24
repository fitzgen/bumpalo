#![cfg(feature = "emplace")]

use crate::check::check;
use bumpalo::Bump;
use mutatis::check::CheckResult;
use mutatis::Mutate;
use std::alloc::Allocator;
use std::alloc::Layout;
use std::mem;
use std::ptr::NonNull;

fn emplace_slice_fill_copy<T: Copy>(bump: &Bump, len: usize, value: T) -> &mut [T] {
    std::boxed::Box::leak(
        bump.emplace_slice_with_capacity(len)
            .write_iter(std::iter::repeat(value).take(len)),
    )
}

fn try_emplace_slice_fill_copy<T: Copy>(
    bump: &Bump,
    len: usize,
    value: T,
) -> Result<&mut [T], std::alloc::AllocError> {
    bump.try_emplace_slice_with_capacity(len)
        .map(|place| std::boxed::Box::leak(place.write_iter(std::iter::repeat(value).take(len))))
}

const MAX_ALLOCATOR_OPS: usize = 64;
const MAX_ALLOCATOR_SLICE_LEN: usize = 96;
const MAX_ALLOCATOR_LIMIT: usize = 4096;
const MAX_LAYOUT_ALLOC_SIZE: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Mutate)]
struct BigValue {
    data: [u64; 32],
}

#[derive(Clone, Copy, Debug, Mutate)]
enum Elems<T, U> {
    OneT(T),
    TwoT(T, T),
    FourT(T, T, T, T),
    OneU(U),
    TwoU(U, U),
    FourU(U, U, U, U),
}

fn overlap((a1, a2): (usize, usize), (b1, b2): (usize, usize)) -> bool {
    assert!(a1 < a2);
    assert!(b1 < b2);
    a1 < b2 && b1 < a2
}

// Returns whether `(b1, b2)` is contained in `(a1, a2)`.
fn contains((a1, a2): (usize, usize), (b1, b2): (usize, usize)) -> bool {
    assert!(a1 < a2);
    assert!(b1 < b2);
    a1 <= b1 && b2 <= a2
}

fn range<T>(t: &T) -> (usize, usize) {
    let start = std::ptr::from_ref(t).addr();
    let end = start + mem::size_of::<T>();
    (start, end)
}

#[derive(Clone, Debug, Mutate)]
enum AllocatorOp {
    Alloc { value: u8, len: u8 },
    Reset,
    SetLimit(Option<u16>),
}

#[derive(Clone, Debug, Default, Mutate)]
struct AllocatorProgram(Vec<AllocatorOp>);

#[derive(Clone, Debug, Mutate)]
enum LayoutAllocatorOp {
    Alloc { size: u16, align_log2: u8 },
    Reset,
    SetLimit(Option<u16>),
}

#[derive(Clone, Debug, Default, Mutate)]
struct LayoutAllocatorProgram(Vec<LayoutAllocatorOp>);

fn arbitrary_small_layout(size: u16, align_log2: u8) -> Layout {
    let align = 1usize << (usize::from(align_log2) % 7);
    let max_units = (MAX_LAYOUT_ALLOC_SIZE / align).max(1);
    let units = (usize::from(size) % max_units) + 1;
    Layout::from_size_align(units * align, align).unwrap()
}

fn live_bytes(allocs: &[Vec<u8>]) -> Vec<u8> {
    allocs
        .iter()
        .rev()
        .flat_map(|alloc| alloc.iter().copied())
        .collect()
}

fn assert_chunk_views_match(bump: &mut Bump, live_allocs: &[Vec<u8>]) {
    // Safety: We hold `&mut Bump`, so no allocations can occur while the raw
    // iterator is alive and the iterator cannot be invalidated.
    let raw_chunks: Vec<NonNull<[u8]>> = unsafe { bump.iter_allocated_chunks_raw() }.collect();
    let chunks: Vec<&[_]> = bump.iter_allocated_chunks().collect();
    assert_eq!(raw_chunks.len(), chunks.len());
    for (region, chunk) in raw_chunks.into_iter().zip(chunks.iter().copied()) {
        assert_eq!(
            region.cast::<u8>().as_ptr().cast_const(),
            chunk.as_ptr().cast::<u8>()
        );
        assert_eq!(region.len(), chunk.len());
    }

    let actual_bytes: Vec<u8> = bump
        .iter_allocated_chunks()
        .flat_map(|chunk| {
            chunk.iter().map(|byte| {
                // Safety: This helper is only used after allocating `u8` slices
                // into the arena and after clearing the model on `reset`, so the
                // iterated chunk bytes correspond to initialized live `u8` values.
                unsafe { byte.assume_init() }
            })
        })
        .collect();
    assert_eq!(actual_bytes, live_bytes(live_allocs));
}

fn assert_layout_allocations_match(bump: &mut Bump, live_allocs: &[(usize, usize)]) {
    // Safety: We hold `&mut Bump`, so no allocations can occur while the raw
    // iterator is alive and the iterator cannot be invalidated.
    let raw_chunks: Vec<NonNull<[u8]>> = unsafe { bump.iter_allocated_chunks_raw() }.collect();
    let chunks: Vec<&[_]> = bump.iter_allocated_chunks().collect();
    assert_eq!(raw_chunks.len(), chunks.len());
    for (region, chunk) in raw_chunks.iter().copied().zip(chunks.iter().copied()) {
        assert_eq!(
            region.cast::<u8>().as_ptr().cast_const(),
            chunk.as_ptr().cast::<u8>()
        );
        assert_eq!(region.len(), chunk.len());
    }

    for (i, alloc) in live_allocs.iter().enumerate() {
        assert!(raw_chunks.iter().any(|region| {
            let ptr = region.cast::<u8>().as_ptr().addr();
            let chunk = (ptr, ptr + region.len());
            contains(chunk, *alloc)
        }));
        for other in &live_allocs[i + 1..] {
            assert!(!overlap(*alloc, *other));
        }
    }
}

#[derive(Clone, Copy, Debug, Mutate)]
enum RawCheckpointOp {
    TakeCheckpoint,
    ResetToCheckpoint,
    DropCheckpoint,
    Alloc(u8, usize),
    Realloc(u8, usize),
    Dealloc,
    DropLargeEmplace,
}

impl RawCheckpointOp {
    const MAX_SIZE: usize = 100;
    const LARGE_SIZE: usize = 4096;
}

#[test]
fn can_allocate_big_values() -> CheckResult<Vec<BigValue>> {
    check().run(|values: &Vec<BigValue>| -> Result<(), String> {
        let bump = Bump::new();
        let mut alloced = vec![];

        for vals in values.iter().copied() {
            alloced.push(bump.emplace().write(vals));
        }

        for (val, alloc) in values.iter().zip(alloced.into_iter()) {
            assert_eq!(val, &*alloc);
        }
        Ok(())
    })
}

#[test]
fn big_allocations_never_overlap() -> CheckResult<Vec<BigValue>> {
    check().run(|values: &Vec<BigValue>| -> Result<(), String> {
        let bump = Bump::new();
        let mut alloced = vec![];

        for v in values.iter().copied() {
            let a = std::boxed::Box::leak(bump.emplace().write(v));
            let start = std::ptr::from_mut(a).cast_const().addr();
            let end = unsafe { std::ptr::from_mut(a).cast_const().offset(1).addr() };
            let range = (start, end);

            for r in &alloced {
                assert!(!overlap(*r, range));
            }

            alloced.push(range);
        }
        Ok(())
    })
}

#[test]
fn can_allocate_heterogeneous_things_and_they_dont_overlap() -> CheckResult<Vec<Elems<u8, u64>>> {
    check().run(|things: &Vec<Elems<u8, u64>>| -> Result<(), String> {
        let bump = Bump::new();
        let mut ranges = vec![];

        for t in things.iter().copied() {
            let r = match t {
                Elems::OneT(a) => range(std::boxed::Box::leak(bump.emplace().write(a))),
                Elems::TwoT(a, b) => range(std::boxed::Box::leak(bump.emplace().write([a, b]))),
                Elems::FourT(a, b, c, d) => {
                    range(std::boxed::Box::leak(bump.emplace().write([a, b, c, d])))
                }
                Elems::OneU(a) => range(std::boxed::Box::leak(bump.emplace().write(a))),
                Elems::TwoU(a, b) => range(std::boxed::Box::leak(bump.emplace().write([a, b]))),
                Elems::FourU(a, b, c, d) => {
                    range(std::boxed::Box::leak(bump.emplace().write([a, b, c, d])))
                }
            };

            for s in &ranges {
                assert!(!overlap(r, *s));
            }

            ranges.push(r);
        }
        Ok(())
    })
}

#[test]
fn test_alignment_chunks() -> CheckResult<Vec<usize>> {
    check().run(|sizes: &Vec<usize>| -> Result<(), String> {
        const SUPPORTED_ALIGNMENTS: &[usize] = &[1, 2, 4, 8, 16];
        for &alignment in SUPPORTED_ALIGNMENTS {
            let mut b = Bump::builder().capacity(513).build();
            let mut sizes = sizes
                .iter()
                .map(|&size| (size % 10) * alignment)
                .collect::<Vec<_>>();

            for &size in &sizes {
                let layout = std::alloc::Layout::from_size_align(size, alignment).unwrap();
                let ptr = b.allocate(layout).unwrap().cast::<u8>().as_ptr().addr();
                assert_eq!(ptr % alignment, 0);
            }

            for chunk in b.iter_allocated_chunks() {
                let mut remaining = chunk.len();
                while remaining > 0 {
                    let size = sizes.pop().expect("too many bytes in the chunk output");
                    assert!(remaining >= size, "returned chunk contained padding");
                    remaining -= size;
                }
            }
            assert_eq!(sizes.into_iter().sum::<usize>(), 0);
        }
        Ok(())
    })
}

#[test]
fn alloc_slices() -> CheckResult<Vec<(u8, usize)>> {
    check().run(|allocs: &Vec<(u8, usize)>| -> Result<(), String> {
        let b = Bump::new();
        let mut allocated: Vec<(usize, usize)> = vec![];
        for (val, len) in allocs.iter().copied() {
            let len = len % 100;
            let s = emplace_slice_fill_copy(&b, len, val);

            assert_eq!(s.len(), len);
            assert!(s.iter().all(|v| v == &val));

            let range = (s.as_ptr().addr(), unsafe { s.as_ptr().add(s.len()).addr() });
            for r in &allocated {
                let no_overlap = range.1 <= r.0 || r.1 <= range.0;
                assert!(no_overlap);
            }
            allocated.push(range);
        }
        Ok(())
    })
}

#[test]
fn alloc_strs() -> CheckResult<Vec<String>> {
    check().run(|strings: &Vec<String>| -> Result<(), String> {
        let b = Bump::new();
        let allocated: Vec<&str> = strings
            .iter()
            .map(|s| &*std::boxed::Box::leak(b.emplace_str().write_str(s)))
            .collect();
        for (expected, actual) in strings.iter().zip(allocated) {
            assert_eq!(expected, actual);
        }
        Ok(())
    })
}

#[test]
fn all_allocations_in_a_chunk() -> CheckResult<Vec<BigValue>> {
    check().run(|values: &Vec<BigValue>| -> Result<(), String> {
        let b = Bump::new();
        let allocated: Vec<&BigValue> = values
            .iter()
            .copied()
            .map(|val| &*std::boxed::Box::leak(b.emplace().write(val)))
            .collect();
        let chunks: Vec<NonNull<[u8]>> = unsafe { b.iter_allocated_chunks_raw() }.collect();
        for alloc in allocated.into_iter() {
            assert!(chunks.iter().any(|region| {
                let ptr = region.cast::<u8>().as_ptr().addr();
                let chunk = (ptr, ptr + region.len());
                contains(chunk, range(alloc))
            }));
        }
        Ok(())
    })
}

#[test]
fn chunks_and_raw_chunks_are_same() -> CheckResult<Vec<BigValue>> {
    check().run(|values: &Vec<BigValue>| -> Result<(), String> {
        let mut b = Bump::new();
        for val in values.iter().copied() {
            std::boxed::Box::leak(b.emplace().write(val));
        }
        let raw_chunks: Vec<NonNull<[u8]>> = unsafe { b.iter_allocated_chunks_raw() }.collect();
        let chunks: Vec<&[_]> = b.iter_allocated_chunks().collect();
        assert_eq!(raw_chunks.len(), chunks.len());
        for (region, chunk) in raw_chunks.into_iter().zip(chunks) {
            assert_eq!(
                region.cast::<u8>().as_ptr().cast_const(),
                chunk.as_ptr().cast::<u8>()
            );
            assert_eq!(region.len(), chunk.len());
        }
        Ok(())
    })
}

#[test]
fn limit_is_never_exceeded() -> CheckResult<usize> {
    check().run(|limit: &usize| -> Result<(), String> {
        // Keep the limit modestly sized so that the test stays fast.
        let limit = *limit % (16 * 1024);

        let bump = Bump::new();

        bump.set_allocation_limit(Some(limit));

        // The exact numbers here on how much to allocate are a bit murky
        // but we have two main goals.
        //
        // 1. Attempt to allocate over the allocation limit imposed
        // 2. Allocate in increments small enough that at least a few
        //    allocations succeed
        let layout = std::alloc::Layout::array::<u8>(limit / 16).unwrap();
        for _ in 0..32 {
            let _ = bump.allocate(layout);
        }

        if bump.allocated_bytes() <= limit {
            Ok(())
        } else {
            Err("property returned `false`".to_string())
        }
    })
}

#[test]
fn allocated_bytes_including_metadata() -> CheckResult<Vec<usize>> {
    check().run(|allocs: &Vec<usize>| -> Result<(), String> {
        let b = Bump::new();
        let mut slice_bytes = 0;
        let allocs_len = allocs.len();
        for len in allocs.iter().copied() {
            const MAX_LEN: usize = 512;
            let len = len % MAX_LEN;
            emplace_slice_fill_copy(&b, len, 0);
            slice_bytes += len;
            let allocated_bytes = b.allocated_bytes();
            let allocated_bytes_including_metadata = b.allocated_bytes_including_metadata();
            if slice_bytes == 0 {
                assert_eq!(allocated_bytes, 0);
                assert_eq!(allocated_bytes_including_metadata, 0);
            } else {
                assert!(allocated_bytes >= slice_bytes);
                assert!(allocated_bytes_including_metadata > allocated_bytes);
                assert!(allocated_bytes_including_metadata < allocated_bytes + allocs_len * 100);
            }
        }
        Ok(())
    })
}

#[test]
fn allocator_operation_sequences_preserve_chunk_views() -> CheckResult<AllocatorProgram> {
    check().run(|program: &AllocatorProgram| -> Result<(), String> {
        let mut bump = Bump::new();
        let mut live_allocs = Vec::new();
        let mut current_limit = None;

        for op in program.0.iter().take(MAX_ALLOCATOR_OPS) {
            match op {
                AllocatorOp::Alloc { value, len } => {
                    let len = usize::from(*len) % MAX_ALLOCATOR_SLICE_LEN;
                    if let Ok(slice) = try_emplace_slice_fill_copy(&bump, len, *value) {
                        assert_eq!(slice, vec![*value; len].as_slice());
                        live_allocs.push(vec![*value; len]);
                    }
                }
                AllocatorOp::Reset => {
                    bump.reset();
                    live_allocs.clear();
                    assert_eq!(bump.allocation_limit(), current_limit);
                }
                AllocatorOp::SetLimit(limit) => {
                    let limit = limit.map(|limit| usize::from(limit) % MAX_ALLOCATOR_LIMIT);
                    bump.set_allocation_limit(limit);
                    current_limit = limit;
                    assert_eq!(bump.allocation_limit(), current_limit);
                }
            }

            assert_chunk_views_match(&mut bump, &live_allocs);
        }
        Ok(())
    })
}

#[test]
fn layout_allocation_sequences_preserve_alignment_and_containment(
) -> CheckResult<LayoutAllocatorProgram> {
    check().run(|program: &LayoutAllocatorProgram| -> Result<(), String> {
        let mut bump = Bump::new();
        let mut live_allocs = Vec::new();
        let mut current_limit = None;

        for op in program.0.iter().take(MAX_ALLOCATOR_OPS) {
            match *op {
                LayoutAllocatorOp::Alloc { size, align_log2 } => {
                    let layout = arbitrary_small_layout(size, align_log2);
                    if let Ok(ptr) = bump.allocate(layout) {
                        let ptr = ptr.cast::<u8>();
                        assert_eq!(ptr.as_ptr().addr() % layout.align(), 0);
                        let range = (ptr.as_ptr().addr(), ptr.as_ptr().addr() + layout.size());
                        for other in &live_allocs {
                            assert!(!overlap(range, *other));
                        }
                        live_allocs.push(range);
                    }
                }
                LayoutAllocatorOp::Reset => {
                    bump.reset();
                    live_allocs.clear();
                    assert_eq!(bump.allocation_limit(), current_limit);
                }
                LayoutAllocatorOp::SetLimit(limit) => {
                    let limit = limit.map(|limit| usize::from(limit) % MAX_ALLOCATOR_LIMIT);
                    bump.set_allocation_limit(limit);
                    current_limit = limit;
                    assert_eq!(bump.allocation_limit(), current_limit);
                }
            }

            assert_layout_allocations_match(&mut bump, &live_allocs);
        }
        Ok(())
    })
}

#[test]
fn extending_from_slice() -> CheckResult<(Vec<usize>, Vec<usize>)> {
    check().run(|input: &(Vec<usize>, Vec<usize>)| -> Result<(), String> {
        let (data1, data2) = input;
        let bump = Bump::new();

        // Create a bumpalo Vec with the contents of `data1`
        let mut vec = std::vec::Vec::new_in(&bump);
        vec.extend_from_slice(data1);
        assert_eq!(vec.as_slice(), data1);

        // Extend the Vec using the contents of `data2`
        vec.extend_from_slice(data2);
        // Confirm that the Vec now has the expected number of items
        assert_eq!(vec.len(), data1.len() + data2.len());
        // Confirm that the beginning of the Vec matches `data1`'s elements
        assert_eq!(&vec[0..data1.len()], data1);
        // Confirm that the end of the Vec matches `data2`'s elements
        assert_eq!(&vec[data1.len()..], data2);
        Ok(())
    })
}

#[test]
fn extending_from_slices() -> CheckResult<Vec<Vec<usize>>> {
    check().run(|data: &Vec<Vec<usize>>| -> Result<(), String> {
        let bump = Bump::new();

        // Convert the Vec<Vec<usize>> into a &[&[usize]]
        let slices_vec: Vec<&[usize]> = data.iter().map(Vec::as_slice).collect();
        let slices = slices_vec.as_slice();

        // Isolate the first slice from the remaining slices. If `slices` is empty,
        // fall back to empty slices for both.
        let (first_slice, remaining_slices) = match slices {
            [head, tail @ ..] => (*head, tail),
            [] => (&[][..], &[][..]),
        };

        // Create a bumpalo `Vec` and populate it with the contents of the first slice.
        let mut vec = std::vec::Vec::new_in(&bump);
        vec.extend_from_slice(first_slice);
        assert_eq!(vec.as_slice(), first_slice);

        // Append all of the other slices onto the end of the Vec
        for slice in remaining_slices {
            vec.extend_from_slice(slice);
        }

        let total_length: usize = slices.iter().map(|s| s.len()).sum();
        assert_eq!(vec.len(), total_length);

        let total_data: Vec<usize> = slices.iter().flat_map(|s| s.iter().copied()).collect();
        assert_eq!(vec.as_slice(), total_data.as_slice());
        Ok(())
    })
}

#[test]
fn compare_extending_from_slice_and_from_slices() -> CheckResult<Vec<Vec<usize>>> {
    check().run(|data: &Vec<Vec<usize>>| -> Result<(), String> {
        let bump = Bump::new();

        // Convert the Vec<Vec<usize>> into a &[&[usize]]
        let slices_vec: Vec<&[usize]> = data.iter().map(Vec::as_slice).collect();
        let slices = slices_vec.as_slice();

        // Isolate the first slice from the remaining slices. If `slices` is empty,
        // fall back to empty slices for both.
        let (first_slice, remaining_slices) = match slices {
            [head, tail @ ..] => (*head, tail),
            [] => (&[][..], &[][..]),
        };

        // Create a bumpalo `Vec` and populate it with the contents of the first slice.
        let mut vec1 = std::vec::Vec::new_in(&bump);
        vec1.extend_from_slice(first_slice);
        assert_eq!(vec1.as_slice(), first_slice);

        // Append each remaining slice individually
        for slice in remaining_slices {
            vec1.extend_from_slice(slice);
        }

        // Create a second Vec populated with the contents of the first slice.
        let mut vec2 = std::vec::Vec::new_in(&bump);
        vec2.extend_from_slice(first_slice);
        assert_eq!(vec2.as_slice(), first_slice);

        // Append the remaining slices en masse
        for slice in remaining_slices {
            vec2.extend_from_slice(slice);
        }

        // Confirm that the two approaches to extending a Vec resulted in the same data
        assert_eq!(vec1, vec2);
        Ok(())
    })
}

#[test]
fn stress_raw_checkpoints() -> CheckResult<Vec<RawCheckpointOp>> {
    check().run(|ops: &Vec<RawCheckpointOp>| -> Result<(), String> {
        use bumpalo::RawCheckpoint;

        const MAX_OPS: usize = 100;

        let bump = Bump::builder().capacity(64).build();
        let alloc = &bump;

        // The set of live allocations, as well as their expected fill byte and
        // layout. Can be set to `None` to mark an allocation as no-longer live.
        let mut live_allocs: Vec<Option<(u8, NonNull<u8>, Layout)>> = Vec::new();

        // The raw checkpoints we've made as well as the index that
        // `live_allocs` needs to be truncated to upon checkpoint reset to
        // remove allocations that aren't live anymore after the reset.
        let mut checkpoints: Vec<(usize, RawCheckpoint)> = Vec::new();

        for op in ops.iter().copied().take(MAX_OPS) {
            match op {
                RawCheckpointOp::TakeCheckpoint => {
                    checkpoints.push((live_allocs.len(), bump.raw_checkpoint()));
                }
                RawCheckpointOp::ResetToCheckpoint => {
                    if let Some((n, checkpoint)) = checkpoints.pop() {
                        unsafe {
                            bump.reset_to_raw_checkpoint(checkpoint);
                        }
                        live_allocs.truncate(n);
                    }
                }
                RawCheckpointOp::DropCheckpoint => {
                    checkpoints.pop();
                }
                RawCheckpointOp::Alloc(byte, size) => {
                    let size = size % RawCheckpointOp::MAX_SIZE;
                    let layout = Layout::from_size_align(size, 1).unwrap();
                    if let Ok(ptr) = alloc.allocate(layout) {
                        let ptr = ptr.cast::<u8>();
                        unsafe {
                            std::ptr::write_bytes(ptr.as_ptr(), byte, size);
                        }
                        live_allocs.push(Some((byte, ptr, layout)));
                    }
                }
                RawCheckpointOp::Realloc(byte, new_size) => {
                    let new_size = new_size % RawCheckpointOp::MAX_SIZE;
                    if let Some(&Some((_, ptr, old_layout))) = live_allocs.last() {
                        if new_size == 0 {
                            continue;
                        }
                        let new_layout =
                            Layout::from_size_align(new_size, old_layout.align()).unwrap();
                        let result = if new_size <= old_layout.size() {
                            unsafe { alloc.shrink(ptr, old_layout, new_layout) }
                        } else {
                            unsafe { alloc.grow(ptr, old_layout, new_layout) }
                        };
                        if let Ok(new_ptr) = result {
                            let new_ptr = new_ptr.cast::<u8>();
                            unsafe {
                                std::ptr::write_bytes(new_ptr.as_ptr(), byte, new_size);
                            }
                            // Model reallocations as freeing the old pointer
                            // and allocating a new one, as that is what they do
                            // in the limit.
                            *live_allocs.last_mut().unwrap() = None;
                            live_allocs.push(Some((byte, new_ptr, new_layout)));
                        }
                    }
                }
                RawCheckpointOp::Dealloc => {
                    if let Some(&Some((_, ptr, layout))) = live_allocs.last() {
                        *live_allocs.last_mut().unwrap() = None;
                        unsafe {
                            alloc.deallocate(ptr, layout);
                        }
                    }
                }
                RawCheckpointOp::DropLargeEmplace => {
                    let place = bump
                        .try_emplace::<[u8; RawCheckpointOp::LARGE_SIZE]>()
                        .unwrap();
                    drop(place);

                    assert!(
                        bump.chunk_capacity() >= RawCheckpointOp::LARGE_SIZE,
                        "dropping a large emplace should leave the chunk reusable"
                    );
                }
            }

            // Verify that all of the live allocations have their expected
            // values (and weren't overwritten by any bogus allocation or heap
            // corruption).
            for &entry in &live_allocs {
                if let Some((byte, ptr, layout)) = entry {
                    let slice = unsafe { std::slice::from_raw_parts(ptr.as_ptr(), layout.size()) };
                    for (i, &b) in slice.iter().enumerate() {
                        assert_eq!(
                            b,
                            byte,
                            "byte mismatch at offset {i} in allocation of size {}",
                            layout.size()
                        );
                    }
                }
            }
        }
        Ok(())
    })
}

#![cfg(feature = "emplace")]

use crate::check::check;
use bumpalo::Bump;
use mutatis::check::CheckResult;
use mutatis::mutators as m;
use mutatis::Result as MutatisResult;
use mutatis::{Candidates, Context, DefaultMutate, Generate, Mutate};
use std::alloc::{Allocator, Layout};
use std::cell::Cell;
use std::iter::repeat;
use std::mem;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

const MAX_EMPLACE_OPS: usize = 64;
const MAX_EMPLACE_EXTEND_LEN: usize = 32;
const MAX_EMPLACE_RESERVE: usize = 64;
const MAX_EMPLACE_PLACES: usize = 4;
const MAX_EMPLACE_CAPACITY: usize = 256;

#[derive(Clone, Copy, Debug, Default)]
struct BoundedUsize<const MAX: usize>(usize);

#[derive(Default)]
struct BoundedUsizeMutator<const MAX: usize>;

impl<const MAX: usize> DefaultMutate for BoundedUsize<MAX> {
    type DefaultMutate = BoundedUsizeMutator<MAX>;
}

impl<const MAX: usize> Generate<BoundedUsize<MAX>> for BoundedUsizeMutator<MAX> {
    fn generate(&mut self, context: &mut Context) -> MutatisResult<BoundedUsize<MAX>> {
        self.generate_via_mutate(context, 1)
    }
}

impl<const MAX: usize> Mutate<BoundedUsize<MAX>> for BoundedUsizeMutator<MAX> {
    fn mutate(
        &mut self,
        candidates: &mut Candidates<'_>,
        value: &mut BoundedUsize<MAX>,
    ) -> MutatisResult<()> {
        m::mrange(0..=MAX).mutate(candidates, &mut value.0)
    }
}

type PlaceIndex = BoundedUsize<{ MAX_EMPLACE_PLACES - 1 }>;
type ReserveAmount = BoundedUsize<{ MAX_EMPLACE_RESERVE - 1 }>;
type ResetCapacity = BoundedUsize<MAX_EMPLACE_CAPACITY>;

#[derive(Clone, Debug, Mutate)]
enum EmplaceSliceOp {
    Push {
        place: PlaceIndex,
        value: u8,
    },
    Extend {
        place: PlaceIndex,
        values: Vec<u8>,
    },
    Reserve {
        place: PlaceIndex,
        additional: ReserveAmount,
    },
    ShrinkToFit {
        place: PlaceIndex,
    },
    ResetPlace {
        place: PlaceIndex,
        capacity: Option<ResetCapacity>,
    },
}

#[derive(Clone, Debug, Default, Mutate)]
struct EmplaceSliceProgram(Vec<EmplaceSliceOp>);

fn range_of<T>(p: *const T, len: usize) -> (usize, usize) {
    let start = p.addr();
    let end = start + mem::size_of::<T>() * len;
    (start, end)
}

fn ranges_overlap(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

fn place(index: usize) -> PlaceIndex {
    BoundedUsize(index)
}

fn reserve(additional: usize) -> ReserveAmount {
    BoundedUsize(additional)
}

fn capacity(capacity: usize) -> ResetCapacity {
    BoundedUsize(capacity)
}

fn reset_place(index: usize, requested_capacity: Option<usize>) -> EmplaceSliceOp {
    EmplaceSliceOp::ResetPlace {
        place: place(index),
        capacity: requested_capacity.map(capacity),
    }
}

fn emplace_slice_operation_corpus() -> Vec<EmplaceSliceProgram> {
    let mut cross_chunk_growth = vec![EmplaceSliceOp::Push {
        place: place(1),
        value: 42,
    }];
    for _ in 0..10 {
        cross_chunk_growth.push(reset_place(2, Some(256)));
        cross_chunk_growth.push(reset_place(3, Some(256)));
    }
    cross_chunk_growth.extend([
        EmplaceSliceOp::Reserve {
            place: place(0),
            additional: reserve(63),
        },
        reset_place(0, None),
    ]);

    vec![
        // Issue #344 reproducer: grow place 0 after place 1 was allocated, then
        // drop place 0 while place 1 remains live.
        EmplaceSliceProgram(vec![
            EmplaceSliceOp::Push {
                place: place(0),
                value: 1,
            },
            EmplaceSliceOp::Push {
                place: place(1),
                value: 42,
            },
            EmplaceSliceOp::Reserve {
                place: place(0),
                additional: reserve(63),
            },
            reset_place(0, None),
        ]),
        // Fill later allocations across chunks before growing and dropping
        // the earlier place.
        EmplaceSliceProgram(cross_chunk_growth),
        // Exercise the ordinary operation interleavings, including growth,
        // shrinking, and replacement with an explicit capacity.
        EmplaceSliceProgram(vec![
            EmplaceSliceOp::Push {
                place: place(0),
                value: 1,
            },
            EmplaceSliceOp::Push {
                place: place(1),
                value: 2,
            },
            EmplaceSliceOp::Extend {
                place: place(0),
                values: vec![3, 4, 5],
            },
            EmplaceSliceOp::ShrinkToFit { place: place(1) },
            EmplaceSliceOp::Reserve {
                place: place(0),
                additional: reserve(63),
            },
            reset_place(0, Some(17)),
            EmplaceSliceOp::Extend {
                place: place(1),
                values: vec![6, 7],
            },
        ]),
        // Exercise zero-capacity places and empty writes.
        EmplaceSliceProgram(vec![
            reset_place(0, Some(0)),
            EmplaceSliceOp::Extend {
                place: place(0),
                values: vec![],
            },
            EmplaceSliceOp::Push {
                place: place(1),
                value: 8,
            },
            EmplaceSliceOp::Reserve {
                place: place(0),
                additional: reserve(63),
            },
            reset_place(0, Some(0)),
        ]),
    ]
}

#[test]
fn growing_place_drop_preserves_intervening_allocation() {
    let bump = Bump::builder().capacity(8192).build();

    let mut place = bump.emplace_slice_with_capacity::<u8>(1);
    place.push(1);

    let survivor = std::boxed::Box::leak(bump.emplace().write(42_u64));
    let survivor_range = range_of(std::ptr::from_mut(survivor).cast_const(), 1);

    place.reserve_exact(256);
    drop(place);

    let replacement = bump
        .emplace_slice_with_capacity(512)
        .clone_slice(&[0_u8; 512]);

    assert!(!ranges_overlap(
        survivor_range,
        range_of(replacement.as_ptr(), replacement.len())
    ));
    assert_eq!(*survivor, 42);
}

#[test]
fn growing_place_drop_keeps_intervening_chunk() {
    let bump = Bump::new();
    let mut place = bump.emplace_slice_with_capacity::<u8>(1);
    place.push(1);
    let survivor = bump.emplace().write(42_u64);
    place.reserve_exact(bump.chunk_capacity() + 4096);
    let grown = bump.allocated_bytes();
    drop(place);
    assert_eq!(bump.allocated_bytes(), grown);
    assert_eq!(*survivor, 42);
}

#[test]
fn emplace_single_roundtrip() -> CheckResult<Vec<u64>> {
    check().run(|values: &Vec<u64>| -> Result<(), String> {
        let bump = Bump::new();
        let mut ranges = vec![];

        for v in values {
            let r = std::boxed::Box::leak(bump.emplace().write(*v));
            assert_eq!(*r, *v);
            let rng = range_of(std::ptr::from_mut(r).cast_const(), 1);
            assert_eq!(
                std::ptr::from_mut(r).cast_const().addr() % mem::align_of::<u64>(),
                0
            );
            for prev in &ranges {
                assert!(!ranges_overlap(rng, *prev));
            }
            ranges.push(rng);
        }
        Ok(())
    })
}

#[test]
fn try_emplace_single_roundtrip() -> CheckResult<Vec<u32>> {
    check().run(|values: &Vec<u32>| -> Result<(), String> {
        let bump = Bump::new();
        for v in values {
            let r = std::boxed::Box::leak(bump.try_emplace().unwrap().write(*v));
            assert_eq!(*r, *v);
            assert_eq!(
                std::ptr::from_mut(r).cast_const().addr() % mem::align_of::<u32>(),
                0
            );
        }
        Ok(())
    })
}

#[test]
fn emplace_slice_operation_sequences() -> CheckResult<EmplaceSliceProgram> {
    check().run_with(
        m::default::<EmplaceSliceProgram>(),
        emplace_slice_operation_corpus(),
        |program: &EmplaceSliceProgram| -> Result<(), String> {
            let bump = Bump::new();

            let mut places: Vec<_> = (0..MAX_EMPLACE_PLACES)
                .map(|_| bump.emplace_slice::<u8>())
                .collect();
            let mut models = vec![Vec::new(); MAX_EMPLACE_PLACES];

            for op in program.0.iter().take(MAX_EMPLACE_OPS) {
                match op {
                    EmplaceSliceOp::Push { place, value } => {
                        places[place.0].push(*value);
                        models[place.0].push(*value);
                    }
                    EmplaceSliceOp::Extend { place, values } => {
                        let values = &values[..values.len().min(MAX_EMPLACE_EXTEND_LEN)];
                        places[place.0].extend(values.iter().copied());
                        models[place.0].extend(values.iter().copied());
                    }
                    EmplaceSliceOp::Reserve { place, additional } => {
                        places[place.0].reserve(additional.0);
                        assert!(places[place.0].capacity() >= places[place.0].len() + additional.0);
                    }
                    EmplaceSliceOp::ShrinkToFit { place } => {
                        places[place.0].shrink_to_fit();
                    }
                    EmplaceSliceOp::ResetPlace { place, capacity } => {
                        let old_place = places.remove(place.0);
                        drop(old_place);
                        let new_place = match capacity {
                            Some(capacity) => bump.emplace_slice_with_capacity(capacity.0),
                            None => bump.emplace_slice(),
                        };
                        places.insert(place.0, new_place);
                        models[place.0].clear();
                    }
                }

                for (place, model) in places.iter().zip(&models) {
                    assert_eq!(place.len(), model.len());
                    assert!(place.capacity() >= place.len());
                    assert_eq!(place.as_slice(), model.as_slice());
                }
            }

            for (place, model) in places.into_iter().zip(models) {
                let result = place.finish();
                assert_eq!(&*result, model.as_slice());
            }
            Ok(())
        },
    )
}

#[test]
fn emplace_slice_copy() -> CheckResult<Vec<u8>> {
    check().run(|data: &Vec<u8>| -> Result<(), String> {
        // Sweep the initial capacity across values below, equal to, and above
        // the data length. This exercises all cases of our capacity-growing
        // behavior.
        for capacity in 0..=(data.len() + 2).min(10) {
            let bump = Bump::new();
            let place = bump.emplace_slice_with_capacity(capacity);
            let result = place.clone_slice(data.as_slice());
            assert_eq!(&*result, data.as_slice());
        }
        Ok(())
    })
}

#[test]
fn emplace_slice_clone() -> CheckResult<Vec<u8>> {
    check().run(|data: &Vec<u8>| -> Result<(), String> {
        // See comment in `emplace_slice_copy`.
        for capacity in 0..=(data.len() + 2).min(10) {
            let bump = Bump::new();
            let place = bump.emplace_slice_with_capacity(capacity);
            let result = place.clone_slice(data.as_slice());
            assert_eq!(&*result, data.as_slice());
        }
        Ok(())
    })
}

#[test]
fn emplace_slice_write_iter() -> CheckResult<Vec<u8>> {
    check().run(|data: &Vec<u8>| -> Result<(), String> {
        let bump = Bump::new();
        let place = bump.emplace_slice::<u8>();
        let result = place.write_iter(data.iter().copied());
        assert_eq!(&*result, data.as_slice());
        Ok(())
    })
}

#[test]
fn emplace_str_roundtrip() -> CheckResult<Vec<String>> {
    check().run(|strings: &Vec<String>| -> Result<(), String> {
        let bump = Bump::new();
        for s in strings {
            let r = bump.emplace_str_with_capacity(s.len()).write_str(s);
            assert_eq!(&*r, s.as_str());
        }
        Ok(())
    })
}

#[test]
fn emplace_str_push_chars() -> CheckResult<String> {
    check().run(|s: &String| -> Result<(), String> {
        let bump = Bump::new();
        let mut place = bump.emplace_str();
        for c in s.chars() {
            place.push(c);
        }
        let result = place.finish();
        assert_eq!(&*result, s.as_str());
        Ok(())
    })
}

#[test]
fn emplace_str_push_strs() -> CheckResult<Vec<String>> {
    check().run(|parts: &Vec<String>| -> Result<(), String> {
        let bump = Bump::new();
        let mut place = bump.emplace_str();
        let mut model = String::new();
        for part in parts {
            place.push_str(part);
            model.push_str(part);
        }
        let result = place.finish();
        assert_eq!(&*result, model.as_str());
        Ok(())
    })
}

#[derive(Clone, Copy, Debug, Mutate)]
enum NoOverlapOp {
    EmplaceU32,
    EmplaceU64,
    EmplaceSliceWithCapacity,
    EmplaceStr,
}

#[test]
fn heterogeneous_emplace_no_overlap() -> CheckResult<Vec<NoOverlapOp>> {
    check().run(|ops: &Vec<NoOverlapOp>| -> Result<(), String> {
        let bump = Bump::new();
        let mut ranges: Vec<(usize, usize)> = vec![];

        for (i, op) in ops.iter().enumerate() {
            let range = match op {
                NoOverlapOp::EmplaceU32 => {
                    let r = std::boxed::Box::leak(bump.emplace().write(u32::try_from(i).unwrap()));
                    range_of(std::ptr::from_mut(r).cast_const(), 1)
                }
                NoOverlapOp::EmplaceU64 => {
                    let r = std::boxed::Box::leak(bump.emplace().write(u64::try_from(i).unwrap()));
                    range_of(std::ptr::from_mut(r).cast_const(), 1)
                }
                NoOverlapOp::EmplaceSliceWithCapacity => {
                    let data = [u8::try_from(i % (usize::from(u8::MAX) + 1)).unwrap(); 4];
                    let r = std::boxed::Box::leak(
                        bump.emplace_slice_with_capacity(4).clone_slice(&data),
                    );
                    range_of(r.as_ptr(), r.len())
                }
                NoOverlapOp::EmplaceStr => {
                    let s = std::boxed::Box::leak(bump.emplace_str().write_str("hi"));
                    range_of(s.as_ptr(), s.len())
                }
            };
            if range.0 != range.1 {
                for prev in &ranges {
                    assert!(
                        !ranges_overlap(range, *prev),
                        "overlap: {:?} vs {:?}",
                        range,
                        prev
                    );
                }
                ranges.push(range);
            }
        }
        Ok(())
    })
}

#[test]
fn emplace_deallocates_on_drop() -> CheckResult<Vec<u64>> {
    check().run(|values: &Vec<u64>| -> Result<(), String> {
        let bump = Bump::new();
        for v in values {
            let capacity_before = bump.chunk_capacity();
            {
                let place = bump.emplace::<u64>();
                drop(place);
            }
            let capacity_after = bump.chunk_capacity();

            // Dropping the box should leave the allocation reusable when it is
            // the bump's most recent allocation.
            assert!(
                capacity_before <= capacity_after,
                "capacity should be at least restored on drop: before={}, after={}",
                capacity_before,
                capacity_after
            );

            // Verify we can still allocate correctly after deallocation.
            let r = std::boxed::Box::leak(bump.emplace().write(*v));
            assert_eq!(*r, *v);
        }
        Ok(())
    })
}

#[test]
fn emplace_slice_deallocates_on_drop() -> CheckResult<Vec<u8>> {
    check().run(|lens: &Vec<u8>| -> Result<(), String> {
        let bump = Bump::new();
        for len in lens {
            let len = usize::from(*len) % 16;
            if len == 0 {
                continue;
            }
            let capacity_before = bump.chunk_capacity();
            {
                let place = bump.emplace_slice_with_capacity::<u8>(len);
                drop(place);
            }
            let capacity_after = bump.chunk_capacity();
            assert!(
                capacity_before <= capacity_after,
                "capacity should remain reusable on drop: before={}, after={}",
                capacity_before,
                capacity_after
            );
        }
        Ok(())
    })
}

#[test]
fn alignment_single_values() -> CheckResult<Vec<u64>> {
    check().run(|values: &Vec<u64>| -> Result<(), String> {
        macro_rules! test_align {
            ($align:literal) => {{
                let bump = Bump::builder().min_align::<$align>().build();
                for v in values {
                    let r = std::boxed::Box::leak(bump.emplace().write(*v));
                    let ptr = std::ptr::from_mut(r).cast_const().addr();
                    assert_eq!(ptr % mem::align_of::<u64>(), 0);
                    assert_eq!(ptr % $align, 0);
                    assert_eq!(*r, *v);
                }
            }};
        }
        test_align!(1);
        test_align!(2);
        test_align!(4);
        test_align!(8);
        test_align!(16);
        Ok(())
    })
}

#[test]
fn alignment_slices() -> CheckResult<Vec<Vec<u32>>> {
    check().run(|data: &Vec<Vec<u32>>| -> Result<(), String> {
        macro_rules! test_align {
            ($align:literal) => {{
                let bump = Bump::builder().min_align::<$align>().build();
                for slice in data {
                    let r = bump
                        .emplace_slice_with_capacity(slice.len())
                        .clone_slice(slice);
                    let ptr = r.as_ptr().addr();
                    assert_eq!(ptr % mem::align_of::<u32>(), 0);
                    assert_eq!(ptr % $align, 0);
                    assert_eq!(&*r, slice.as_slice());
                }
            }};
        }
        test_align!(1);
        test_align!(2);
        test_align!(4);
        test_align!(8);
        test_align!(16);
        Ok(())
    })
}

#[test]
fn allocation_limits_respected() -> CheckResult<Vec<Vec<u8>>> {
    check().run(|data: &Vec<Vec<u8>>| -> Result<(), String> {
        let data = data.clone();
        let bump = Bump::new();
        bump.set_allocation_limit(Some(256));

        for slice in &data {
            let slice = &slice[..slice.len().min(64)];
            match bump.try_emplace_slice_with_capacity::<u8>(slice.len()) {
                Ok(place) => {
                    match place.try_clone_slice(slice) {
                        Ok(r) => assert_eq!(&*r, slice),
                        Err(_) => {} // allocation limit hit during copy
                    }
                }
                Err(_) => {} // allocation limit hit
            }
        }
        Ok(())
    })
}

#[test]
fn extend_from_slice() -> CheckResult<(Vec<u8>, Vec<u8>)> {
    check().run(|input: &(Vec<u8>, Vec<u8>)| -> Result<(), String> {
        let (data1, data2) = input;
        let bump = Bump::new();
        let mut place = bump.emplace_slice_with_capacity::<u8>(data1.len());
        place.extend_from_slice(data1);
        assert_eq!(place.as_slice(), data1.as_slice());

        place.extend_from_slice(data2);
        assert_eq!(place.len(), data1.len() + data2.len());
        assert_eq!(&place.as_slice()[..data1.len()], data1.as_slice());
        assert_eq!(&place.as_slice()[data1.len()..], data2.as_slice());
        let _ = place.finish();
        Ok(())
    })
}

#[test]
fn issue_330_emplace_slice_clone_copyable_grows() {
    for &(capacity, len) in &[(1, 2), (1, 10), (4, 6), (4, 8), (4, 100), (16, 17)] {
        let bump = Bump::new();
        let data: Vec<u8> = (0..len).map(|i| u8::try_from(i).unwrap()).collect();
        let place = bump.emplace_slice_with_capacity::<u8>(capacity);
        let result = place.clone_slice(&data);
        assert_eq!(&*result, data.as_slice());
    }

    // The default capacity (from `emplace_slice`) is smaller than the data.
    let bump = Bump::new();
    let data: Vec<u8> = (0..64).collect();
    let result = bump.emplace_slice::<u8>().clone_slice(&data);
    assert_eq!(&*result, data.as_slice());
}

#[test]
fn issue_330_emplace_slice_clone_only_grows() {
    for &(capacity, len) in &[(1, 2), (1, 10), (4, 6), (4, 8), (4, 100), (16, 17)] {
        let bump = Bump::new();
        let data: Vec<String> = (0..len).map(|i| i.to_string()).collect();
        let place = bump.emplace_slice_with_capacity::<String>(capacity);
        let result = place.clone_slice(&data);
        assert_eq!(&*result, data.as_slice());
    }

    // The default capacity (from `emplace_slice`) is smaller than the data.
    let bump = Bump::new();
    let data: Vec<String> = (0..64).map(|i| i.to_string()).collect();
    let result = bump.emplace_slice::<String>().clone_slice(&data);
    assert_eq!(&*result, data.as_slice());
}

#[test]
fn zero_length_slice_allocations_do_not_consume_space() {
    let b = Bump::new();
    let u8_layout = Layout::new::<u8>();

    let ptr1 = b.allocate(u8_layout).unwrap().cast::<u8>();

    struct MyZeroSizedType;

    b.emplace_slice_with_capacity::<u64>(0).clone_slice(&[]);
    b.emplace_slice_with_capacity::<String>(0).clone_slice(&[]);
    b.emplace_slice_with_capacity::<String>(0);
    b.emplace_slice_with_capacity(0)
        .write_iter(repeat(42u64).take(0));
    b.emplace_slice_with_capacity(0)
        .write_iter(repeat("hello".to_string()).take(0));
    b.emplace_slice_with_capacity(0)
        .write_iter(std::iter::repeat_with(String::default).take(0));
    std::boxed::Box::leak(b.emplace().write(MyZeroSizedType));
    let ptr2 = b
        .emplace_slice_with_capacity(0)
        .write_iter(repeat(42u64).take(0));
    assert_eq!(ptr2.as_ptr().addr() % mem::align_of::<u64>(), 0);

    let ptr3 = b.allocate(u8_layout).unwrap().cast::<u8>();
    assert_eq!(
        ptr1.as_ptr().addr(),
        ptr3.as_ptr().addr() + b.min_align().max(u8_layout.align()),
    );
}

#[test]
fn emplace_slice_deallocates_on_panic() {
    let b = Bump::new();
    let _prefix = b.emplace().write([1u8; 17]);
    let allocated_before = b.allocated_bytes();

    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut place = b.emplace_slice_with_capacity(8);
        for i in 0..8 {
            if i == 3 {
                panic!("boom");
            }
            place.push(i);
        }
    }));

    assert!(result.is_err());
    assert_eq!(b.allocated_bytes(), allocated_before);
}

#[test]
fn emplace_slice_drops_initialized_elements() {
    struct DropCounter(Rc<Cell<usize>>);

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let drops = Rc::new(Cell::new(0));
    let bump = Bump::new();
    {
        let mut place = bump.emplace_slice_with_capacity::<DropCounter>(3);
        for _ in 0..3 {
            place.push(DropCounter(drops.clone()));
        }
    }
    assert_eq!(drops.get(), 3);

    drops.set(0);
    let boxed = bump
        .emplace_slice_with_capacity::<DropCounter>(3)
        .write_iter((0..3).map(|_| DropCounter(drops.clone())));
    drop(boxed);
    assert_eq!(drops.get(), 3);
}

#[test]
fn emplace_slice_drop_panic_drops_elements() {
    struct PanicOnDrop {
        drops: Rc<Cell<usize>>,
        panic: bool,
    }

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
            if self.panic {
                panic!("drop panic");
            }
        }
    }

    let drops = Rc::new(Cell::new(0));
    let bump = Bump::new();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut place = bump.emplace_slice_with_capacity::<PanicOnDrop>(2);
        place.push(PanicOnDrop {
            drops: drops.clone(),
            panic: true,
        });
        place.push(PanicOnDrop {
            drops: drops.clone(),
            panic: false,
        });
    }));

    assert!(result.is_err());
    assert_eq!(drops.get(), 2);
}

#[test]
#[should_panic(expected = "layout size overflowed")]
fn emplace_slice_capacity_overflow() {
    let b = Bump::new();

    b.emplace_slice_with_capacity::<u64>(usize::MAX)
        .write_iter(std::iter::repeat(0u64));
}

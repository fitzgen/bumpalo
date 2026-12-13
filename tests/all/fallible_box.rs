use bumpalo::Bump;
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counted<'a> {
    value: u64,
    drops: &'a Cell<usize>,
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn standard_box_owns_one_value() {
    let bump = Bump::new();
    let drops = Cell::new(0);
    let mut first: std::boxed::Box<Counted<'_>, &Bump> = bump
        .try_box(Counted {
            value: 7,
            drops: &drops,
        })
        .ok()
        .unwrap();
    let sibling = bump.try_box(11_u64).ok().unwrap();
    first.value = 9;
    assert_eq!(first.value, 9);
    drop(first);
    assert_eq!(drops.get(), 1);
    assert_eq!(*sibling, 11);
}

#[test]
fn standard_box_failure_returns_value() {
    let bump = Bump::with_capacity(0);
    bump.set_allocation_limit(Some(0));
    let drops = Cell::new(0);
    let (err, value) = match bump.try_box(Counted {
        value: 23,
        drops: &drops,
    }) {
        Ok(_) => panic!("allocation unexpectedly succeeded"),
        Err(pair) => pair,
    };
    let _ = err;
    assert_eq!(value.value, 23);
    assert_eq!(drops.get(), 0);
    drop(value);
    assert_eq!(drops.get(), 1);
}

#[repr(align(64))]
struct AlignedZst;

static ZST_DROPS: AtomicUsize = AtomicUsize::new(0);

impl Drop for AlignedZst {
    fn drop(&mut self) {
        ZST_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn standard_box_zst_and_alignment() {
    let bump = Bump::with_capacity(0);
    bump.set_allocation_limit(Some(0));
    let before = ZST_DROPS.load(Ordering::SeqCst);
    let boxed = bump.try_box(AlignedZst).ok().unwrap();
    assert_eq!((&*boxed as *const AlignedZst as usize) % 64, 0);
    assert_eq!(bump.allocated_bytes(), 0);
    drop(boxed);
    assert_eq!(ZST_DROPS.load(Ordering::SeqCst), before + 1);

    let other = Bump::new();
    #[repr(align(128))]
    struct Aligned([u8; 3]);
    let boxed = other.try_box(Aligned([1, 2, 3])).ok().unwrap();
    assert_eq!((&*boxed as *const Aligned as usize) % 128, 0);
    assert_eq!(boxed.0, [1, 2, 3]);
}

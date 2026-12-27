#![cfg(feature = "emplace")]

use bumpalo::Bump;
use std::mem::MaybeUninit;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Debug)]
#[repr(align(256))]
struct Tracked {
    value: u64,
    drops: Arc<AtomicUsize>,
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn mutable_uninit_view_excludes_owned_prefix() {
    let bump = Bump::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let mut place = bump.emplace_slice_with_capacity::<Tracked>(3);
    place.push(Tracked {
        value: 7,
        drops: drops.clone(),
    });
    let spare_len = place.capacity() - place.len();
    let spare = place.as_uninit_mut();
    assert_eq!(spare.len(), spare_len);
    // Clearing uninitialized spare slots must leave live owned elements intact.
    for slot in spare {
        *slot = MaybeUninit::uninit();
    }
    assert_eq!(place.as_slice()[0].value, 7);
    place.as_mut_slice()[0].value = 9;
    assert_eq!(place.as_slice()[0].value, 9);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(place);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn full_builder_has_no_mutable_uninit_slots() {
    let bump = Bump::new();
    let mut place = bump.emplace_slice_with_capacity::<Box<u64>>(1);
    place.push(Box::new(17));
    assert!(place.as_uninit_mut().is_empty());
    assert!(place.as_uninit_mut().first_mut().is_none());
    assert_eq!(**place.as_slice().first().unwrap(), 17);
    drop(place);
}

#[test]
fn manually_initialized_spare_slots_can_finalize() {
    let bump = Bump::new();
    let mut place = bump.emplace_slice_with_capacity::<u64>(4);
    place.push(7);
    let capacity = place.capacity();
    for (index, slot) in place.as_uninit_mut().iter_mut().enumerate() {
        slot.write(8 + index as u64);
    }
    // SAFETY: push initialized the prefix, and every spare slot was written above.
    let values = unsafe { place.assume_init() };
    assert_eq!(values.len(), capacity);
    assert_eq!(values[0], 7);
    for (index, value) in values.iter().enumerate().skip(1) {
        assert_eq!(*value, 7 + index as u64);
    }
}

#[test]
fn empty_and_zero_sized_builder_views() {
    let bump = Bump::new();
    let mut empty = bump.emplace_slice_with_capacity::<u64>(0);
    assert!(empty.as_uninit_mut().is_empty());
    assert!(empty.finish().is_empty());

    let mut zst = bump.emplace_slice_with_capacity::<()>(0);
    zst.push(());
    zst.push(());
    assert_eq!(zst.as_uninit_mut().len(), zst.capacity() - 2);
    assert_eq!(zst.as_slice(), &[(), ()]);
    assert_eq!(&*zst.finish(), &[(), ()]);
}

#[test]
fn shared_full_capacity_view_and_initialized_edits_are_preserved() {
    let bump = Bump::new();
    let mut place = bump.emplace_slice_with_capacity::<u32>(4);
    place.push(3);
    place.push(5);
    assert_eq!(place.as_uninit().len(), place.capacity());
    assert_eq!(place.as_uninit_mut().len(), place.capacity() - 2);
    place.as_mut_slice()[0] = 11;
    assert_eq!(&*place.finish(), &[11, 5]);
}

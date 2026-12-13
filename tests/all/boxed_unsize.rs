#![forbid(unsafe_code)]

use bumpalo::{boxed::Box, unsize_box, Bump};
use std::cell::Cell;

trait View {
    fn value(&self) -> u64;
}

struct Parent<'a> {
    value: &'a u64,
    drops: &'a Cell<usize>,
}

impl View for Parent<'_> {
    fn value(&self) -> u64 {
        *self.value
    }
}

impl Drop for Parent<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn unsize_trait_object_preserves_owner() {
    let bump = Bump::new();
    let value = 37;
    let drops = Cell::new(0);
    let concrete = Box::new_in(
        Parent {
            value: &value,
            drops: &drops,
        },
        &bump,
    );
    let address = (&*concrete as *const Parent<'_>) as *const ();
    let erased: Box<'_, dyn View + '_> = unsize_box!(concrete => dyn View + '_);
    assert_eq!(erased.value(), 37);
    assert_eq!((&*erased as *const dyn View) as *const (), address);
    drop(erased);
    assert_eq!(drops.get(), 1);
}

#[test]
fn unsize_slice_evaluates_once() {
    let bump = Bump::new();
    let evaluations = Cell::new(0);
    let elements: Box<'_, [u32]> = unsize_box!({
        evaluations.set(evaluations.get() + 1);
        Box::new_in([1, 2, 3], &bump)
    } => [u32]);
    assert_eq!(evaluations.get(), 1);
    assert_eq!(&*elements, &[1, 2, 3]);
}

#[test]
fn unsize_to_send_sync_object() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Shared<'a> {
        value: &'a u64,
        drops: &'a AtomicUsize,
    }
    impl View for Shared<'_> {
        fn value(&self) -> u64 {
            *self.value
        }
    }
    impl Drop for Shared<'_> {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    let bump = Bump::new();
    let value = 5;
    let drops = AtomicUsize::new(0);
    let concrete = Box::new_in(
        Shared {
            value: &value,
            drops: &drops,
        },
        &bump,
    );
    let address = (&*concrete as *const Shared<'_>) as *const ();
    let erased: Box<'_, dyn View + Send + Sync + '_> =
        unsize_box!(concrete => dyn View + Send + Sync + '_);
    assert_eq!(
        (&*erased as *const (dyn View + Send + Sync)) as *const (),
        address
    );
    std::thread::scope(|scope| {
        scope.spawn(|| assert_eq!(erased.value(), 5));
    });
    drop(erased);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn unsize_slice_drops_each_element_once() {
    struct Element<'a>(&'a Cell<usize>);
    impl Drop for Element<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let bump = Bump::new();
    let drops = Cell::new(0);
    let array = Box::new_in([Element(&drops), Element(&drops), Element(&drops)], &bump);
    let address = (&*array as *const [Element<'_>; 3]) as *const ();
    let slice: Box<'_, [Element<'_>]> = unsize_box!(array => [Element<'_>]);
    assert_eq!(slice.len(), 3);
    assert_eq!(drops.get(), 0);
    assert_eq!((&*slice as *const [Element<'_>]) as *const (), address);
    drop(slice);
    assert_eq!(drops.get(), 3);
}

#[test]
fn unsize_non_unpin_payload() {
    struct Pinned(std::marker::PhantomPinned, u64);
    impl View for Pinned {
        fn value(&self) -> u64 {
            self.1
        }
    }

    let bump = Bump::new();
    let owner = Box::new_in(Pinned(std::marker::PhantomPinned, 3), &bump);
    let erased: Box<'_, dyn View> = unsize_box!(owner => dyn View);
    assert_eq!(erased.value(), 3);
}

use bumpalo::{Bump, ExclusiveBump};

fn assert_send<T: Send>() {}

#[test]
fn exclusive_handle_moves_while_values_remain() {
    assert_send::<ExclusiveBump<'_, 8>>();
    let mut bump = Bump::<8>::with_min_align();
    let handle = bump.exclusive();
    let first = handle.try_alloc(17_u64).unwrap();
    let second = std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let second = handle.try_alloc(29_u64).unwrap();
                second
            })
            .join()
            .unwrap()
    });
    assert_eq!((*first, *second), (17, 29));
    bump.reset();
    assert!(bump.try_alloc(3_u8).is_ok());
}

#[test]
fn exclusive_outputs_outlive_handle_borrows() {
    let mut bump = Bump::new();
    let handle = bump.exclusive();
    let first = handle.try_alloc(1_u64).unwrap();
    let second = handle.try_alloc(2_u64).unwrap();
    *first += 10;
    let third = handle.try_alloc(3_u64).unwrap();
    *second += 20;
    drop(handle);
    assert_eq!((*first, *second, *third), (11, 22, 3));
    bump.reset();
}

#[test]
fn exclusive_limit_delegates() {
    let mut bump = Bump::with_capacity(0);
    let handle = bump.exclusive();
    handle.set_allocation_limit(Some(0));
    assert_eq!(handle.allocation_limit(), Some(0));
    assert!(handle.try_alloc(1_u64).is_err());
    handle.set_allocation_limit(None);
    assert_eq!(*handle.try_alloc(2_u64).unwrap(), 2);
}

#[test]
fn local_non_send_value_does_not_block_handle_transfer() {
    let mut bump = Bump::new();
    let handle = bump.exclusive();
    let local = handle.try_alloc(std::rc::Rc::new(7_u64)).unwrap();
    let remote = std::thread::scope(|scope| {
        scope
            .spawn(move || handle.try_alloc(11_u64).unwrap())
            .join()
            .unwrap()
    });
    assert_eq!(**local, 7);
    assert_eq!(*remote, 11);
}

#[cfg(feature = "boxed")]
#[test]
fn owned_box_moves_with_handle() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct Counted(Arc<AtomicUsize>);
    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let mut bump = Bump::new();
    let handle = bump.exclusive();
    let drops = Arc::new(AtomicUsize::new(0));
    let owner = handle.try_box_owned(Counted(drops.clone())).ok().unwrap();
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let extra = handle.try_box_owned(19_u64).ok().unwrap();
                assert_eq!(*extra, 19);
                drop(owner);
            })
            .join()
            .unwrap();
    });
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    bump.reset();
}

#[cfg(feature = "allocator_api")]
#[test]
fn standard_box_borrows_handle() {
    let mut bump = Bump::new();
    let handle = bump.exclusive();
    let owner = handle.try_box(31_u64).ok().unwrap();
    assert_eq!(*owner, 31);
    drop(owner);
    let value = handle.try_alloc(43_u64).unwrap();
    assert_eq!(*value, 43);
}

#[cfg(feature = "boxed")]
#[test]
fn owned_box_failure_returns_local_value() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct Local<'a>(&'a Cell<usize>, Rc<u64>);
    impl Drop for Local<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let mut bump = Bump::with_capacity(0);
    let handle = bump.exclusive();
    handle.set_allocation_limit(Some(0));
    let drops = Cell::new(0);
    let value = match handle.try_box_owned(Local(&drops, Rc::new(5))) {
        Ok(_) => panic!("allocation unexpectedly succeeded"),
        Err((_, value)) => value,
    };
    assert_eq!(*value.1, 5);
    assert_eq!(drops.get(), 0);
    drop(value);
    assert_eq!(drops.get(), 1);

    handle.set_allocation_limit(None);
    let owner = handle
        .try_box_owned(Local(&drops, Rc::new(7)))
        .ok()
        .unwrap();
    let remote = std::thread::scope(|scope| {
        scope
            .spawn(move || handle.try_alloc(11_u64).unwrap())
            .join()
            .unwrap()
    });
    assert_eq!(*owner.1, 7);
    assert_eq!(*remote, 11);
    drop(owner);
    assert_eq!(drops.get(), 2);
}

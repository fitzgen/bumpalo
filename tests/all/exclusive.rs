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

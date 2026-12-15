#![cfg(feature = "emplace")]

extern crate alloc;

use crate::check::check;
use alloc::boxed::Box;
use bumpalo::Bump;
use mutatis::check::CheckResult;
use mutatis::Mutate;
use std::cell::RefCell;
use std::rc::Rc;

const MAX_BOX_OPS: usize = 64;
const MAX_BOX_LEN: usize = 48;

#[derive(Clone, Debug, Mutate)]
enum BoxOp {
    Push(u8),
    Pop,
    Remove(u8),
    Truncate(u8),
    Clear,
}

#[derive(Clone, Debug, Default, Mutate)]
struct BoxProgram(std::vec::Vec<BoxOp>);

#[derive(Debug)]
struct DropSpy {
    serial: usize,
    payload: u8,
    drops: Rc<RefCell<std::vec::Vec<usize>>>,
}

impl Drop for DropSpy {
    fn drop(&mut self) {
        self.drops.borrow_mut().push(self.serial);
    }
}

#[test]
fn into_raw_aliasing() {
    let bump = Bump::new();
    let boxed = Box::new_in(1, &bump);
    let (raw, allocator) = Box::into_raw_with_allocator(boxed);

    let mut_ref = unsafe { &mut *raw };
    dbg!(mut_ref);
    drop(unsafe { Box::from_raw_in(raw, allocator) });
}

#[test]
fn test_box_basic() {
    let bump = Bump::new();
    let mut value = Box::new_in("hello".to_string(), &bump);
    assert_eq!("hello", &*value);
    *value = "world".to_string();
    assert_eq!("world", &*value);
}

#[test]
fn emplace_write_returns_box() {
    let bump = Bump::new();

    let mut value = bump.emplace().write(1u32);
    assert_eq!(*value, 1);
    *value = 2;
    assert_eq!(&*value, &2);

    let value = bump.emplace().write(3u32);
    assert_eq!(*value, 3);

    let value = bump.emplace().write(String::from("hello"));
    assert_eq!(&*value, "hello");
}

#[test]
fn emplace_slice_finish() {
    let bump = Bump::new();
    let mut place = bump.emplace_slice::<u32>();
    place.push(10);
    place.push(20);

    let mut value = place.finish();
    assert_eq!(&*value, &[10, 20]);
    value[0] = 30;
    assert_eq!(&*value, &[30, 20]);
}

fn _box_is_covariant<'sup, 'sub: 'sup>(
    a: Box<&'sup u32>,
    b: Box<&'sub u32>,
    f: impl Fn(Box<&'sup u32>),
) {
    f(a);
    f(b);
}

#[test]
fn box_is_send() {
    fn assert_send(_: impl Send) {}

    let boxed_bump: Box<Bump> = Box::new(Bump::new());
    assert_send(boxed_bump);
}

/// `Bump` is not `Sync` and therefore, an owning [`alloc::boxed::Box<_, Bump>`]
/// is not `Sync`:
///
/// ```compile_fail
/// extern crate alloc;
///
/// use alloc::boxed::Box;
/// use bumpalo::Bump;
///
/// fn assert_sync<T: Sync>() {}
///
/// fn main() {
///     assert_sync::<Box<u8, Bump>>();
/// }
/// ```
///
/// And a boxed reference [`alloc::boxed::Box<_, &Bump>`] is neither `Sync` nor
/// `Send`:
///
/// ```compile_fail
/// extern crate alloc;
///
/// use alloc::boxed::Box;
/// use bumpalo::Bump;
///
/// fn assert_send<T: Send>() {}
///
/// fn main() {
///     assert_send::<Box<u8, &Bump>>();
/// }
/// ```
///
/// ```compile_fail
/// extern crate alloc;
///
/// use alloc::boxed::Box;
/// use bumpalo::Bump;
///
/// fn assert_sync<T: Sync>() {}
///
/// fn main() {
///     assert_sync::<Box<u8, &Bump>>();
/// }
/// ```
#[allow(dead_code)]
struct _BoxSendSyncCompileFailTests;

#[test]
fn boxed_vec_operation_sequences_drop_exactly_once() -> CheckResult<BoxProgram> {
    check().run(|program: &BoxProgram| -> Result<(), String> {
        let bump = Bump::new();
        let drops = Rc::new(RefCell::new(std::vec::Vec::new()));
        let mut actual = std::vec::Vec::<Box<DropSpy, &Bump>, &Bump>::new_in(&bump);
        let mut expected = std::vec::Vec::<(usize, u8)>::new();
        let mut next_serial = 0usize;

        for op in program.0.iter().take(MAX_BOX_OPS) {
            let checkpoint = drops.borrow().len();
            let mut expected_drops = std::vec::Vec::new();

            match op {
                BoxOp::Push(payload) => {
                    actual.push(Box::new_in(
                        DropSpy {
                            serial: next_serial,
                            payload: *payload,
                            drops: drops.clone(),
                        },
                        &bump,
                    ));
                    expected.push((next_serial, *payload));
                    next_serial += 1;
                }
                BoxOp::Pop => {
                    let actual_payload = actual.pop().map(|boxed| {
                        let payload = boxed.payload;
                        drop(boxed);
                        payload
                    });
                    let expected_payload = expected.pop().map(|(serial, payload)| {
                        expected_drops.push(serial);
                        payload
                    });
                    assert_eq!(actual_payload, expected_payload);
                }
                BoxOp::Remove(index) => {
                    let actual_payload = if actual.is_empty() {
                        None
                    } else {
                        let index = usize::from(*index) % actual.len();
                        Some({
                            let boxed = actual.remove(index);
                            let payload = boxed.payload;
                            drop(boxed);
                            payload
                        })
                    };
                    let expected_payload = if expected.is_empty() {
                        None
                    } else {
                        let index = usize::from(*index) % expected.len();
                        let (serial, payload) = expected.remove(index);
                        expected_drops.push(serial);
                        Some(payload)
                    };
                    assert_eq!(actual_payload, expected_payload);
                }
                BoxOp::Truncate(len) => {
                    let len = usize::from(*len) % (MAX_BOX_LEN + 1);
                    if len < expected.len() {
                        expected_drops.extend(expected[len..].iter().map(|(serial, _)| *serial));
                    }
                    expected.truncate(len);
                    actual.truncate(len);
                }
                BoxOp::Clear => {
                    expected_drops.extend(expected.iter().map(|(serial, _)| *serial));
                    expected.clear();
                    actual.clear();
                }
            }

            let actual_drops = drops.borrow()[checkpoint..].to_vec();
            expected_drops.sort_unstable();
            let mut actual_drops = actual_drops;
            actual_drops.sort_unstable();
            assert_eq!(actual_drops, expected_drops);
            assert_eq!(
                actual
                    .iter()
                    .map(|boxed| boxed.payload)
                    .collect::<std::vec::Vec<_>>(),
                expected
                    .iter()
                    .map(|(_, payload)| *payload)
                    .collect::<std::vec::Vec<_>>(),
            );
        }

        while let Some(boxed) = actual.pop() {
            let checkpoint = drops.borrow().len();
            let payload = boxed.payload;
            let (serial, expected_payload) = expected.pop().unwrap();
            drop(boxed);
            assert_eq!(payload, expected_payload);
            assert_eq!(drops.borrow()[checkpoint..], [serial]);
        }

        assert!(expected.is_empty());
        assert_eq!(drops.borrow().len(), next_serial);
        Ok(())
    })
}

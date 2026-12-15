#![cfg(feature = "emplace")]

use crate::check::check;
use bumpalo::Bump;
use mutatis::check::CheckResult;
use mutatis::Mutate;
use std::cell::{Cell, RefCell};
use std::ops::Deref;

const MAX_VEC_OPS: usize = 64;
const MAX_VEC_LEN: usize = 48;

#[derive(Clone, Debug, Mutate)]
enum VecOp {
    Push(u8),
    Pop,
    Extend(std::vec::Vec<u8>),
    Resize { len: u8, fill: u8 },
    Truncate(u8),
    ShrinkToFit,
}

#[derive(Clone, Debug, Default, Mutate)]
struct VecProgram(std::vec::Vec<VecOp>);

type BumpVec<'a, T> = std::vec::Vec<T, &'a Bump>;

fn apply_vec_op(actual: &mut BumpVec<'_, u8>, expected: &mut std::vec::Vec<u8>, op: &VecOp) {
    match op {
        VecOp::Push(value) => {
            actual.push(*value);
            expected.push(*value);
        }
        VecOp::Pop => {
            assert_eq!(actual.pop(), expected.pop());
        }
        VecOp::Extend(values) => {
            actual.extend_from_slice(&values[..values.len().min(16)]);
            expected.extend_from_slice(&values[..values.len().min(16)]);
        }
        VecOp::Resize { len, fill } => {
            let len = usize::from(*len) % MAX_VEC_LEN;
            actual.resize(len, *fill);
            expected.resize(len, *fill);
        }
        VecOp::Truncate(len) => {
            let len = usize::from(*len) % MAX_VEC_LEN;
            actual.truncate(len);
            expected.truncate(len);
        }
        VecOp::ShrinkToFit => {
            actual.shrink_to_fit();
            expected.shrink_to_fit();
        }
    }

    assert_eq!(actual.as_slice(), expected.as_slice());
    assert!(actual.capacity() >= actual.len());
}

#[test]
fn push_a_bunch_of_items() {
    let bump = Bump::new();
    let mut vec = BumpVec::new_in(&bump);
    for x in 0..10_000 {
        vec.push(x);
    }
}

#[test]
fn recursive_vecs() {
    struct Node<'a> {
        myself: Cell<Option<&'a Node<'a>>>,
        edges: Cell<BumpVec<'a, &'a Node<'a>>>,
    }

    let bump = Bump::new();
    let node1: &Node = std::boxed::Box::leak(bump.emplace().write(Node {
        myself: Cell::new(None),
        edges: Cell::new(BumpVec::new_in(&bump)),
    }));
    let node2: &Node = std::boxed::Box::leak(bump.emplace().write(Node {
        myself: Cell::new(None),
        edges: Cell::new(BumpVec::new_in(&bump)),
    }));

    node1.myself.set(Some(node1));
    let mut node1_edges = BumpVec::new_in(&bump);
    node1_edges.extend([node1, node1, node2]);
    node1.edges.set(node1_edges);
    node2.myself.set(Some(node2));
    let mut node2_edges = BumpVec::new_in(&bump);
    node2_edges.extend([node1, node2]);
    node2.edges.set(node2_edges);
}

#[test]
fn vec_resizes_causing_reallocs() -> CheckResult<std::vec::Vec<usize>> {
    check().run(|sizes: &std::vec::Vec<usize>| -> Result<(), String> {
        let bump = Bump::new();
        let mut vec = BumpVec::new_in(&bump);

        for len in sizes.iter().copied() {
            let len = std::cmp::max(std::cmp::min(len, 1 << 15), 1 << 7);
            vec.resize(len, 0);
            vec.shrink_to_fit();
        }
        Ok(())
    })
}

#[test]
fn vec_operation_sequences_match_std() -> CheckResult<VecProgram> {
    check().run(|program: &VecProgram| -> Result<(), String> {
        let bump = Bump::new();
        let mut actual = BumpVec::new_in(&bump);
        let mut expected = std::vec::Vec::new();

        for op in program.0.iter().take(MAX_VEC_OPS) {
            apply_vec_op(&mut actual, &mut expected, op);
        }

        assert_eq!(actual.as_slice(), expected.as_slice());
        Ok(())
    })
}

#[test]
fn test_vec_items_get_dropped() {
    struct Foo<'a>(&'a RefCell<String>);
    impl Drop for Foo<'_> {
        fn drop(&mut self) {
            self.0.borrow_mut().push_str("Dropped!");
        }
    }

    let buffer = RefCell::new(String::new());
    let bump = Bump::new();
    {
        let mut vec = BumpVec::new_in(&bump);
        vec.push(Foo(&buffer));
        vec.push(Foo(&buffer));
    }
    assert_eq!("Dropped!Dropped!", buffer.borrow().deref());
}

#[test]
fn test_vec_write() {
    use std::io::Write;

    let bump = Bump::new();
    let mut vec = BumpVec::new_in(&bump);
    assert_eq!(vec.write(&[]).unwrap(), 0);
    vec.flush().unwrap();
    assert_eq!(vec.write(&[1]).unwrap(), 1);
    vec.flush().unwrap();
    vec.write_all(&[2, 3]).unwrap();
    vec.flush().unwrap();
    assert_eq!(vec, &[1, 2, 3]);
}

#[test]
fn panic_in_retain() {
    use std::panic::AssertUnwindSafe;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DROP_COUNT: AtomicUsize = AtomicUsize::new(0);
    DROP_COUNT.store(0, Ordering::SeqCst);

    struct Tracked(i32);
    impl Drop for Tracked {
        fn drop(&mut self) {
            DROP_COUNT.fetch_add(1, Ordering::SeqCst);
        }
    }

    let bump = Bump::new();
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let mut vec = BumpVec::new_in(&bump);
        vec.push(Tracked(1));
        vec.push(Tracked(2));
        vec.push(Tracked(3));
        vec.retain(|item| {
            if item.0 == 2 {
                panic!()
            }
            item.0 != 1
        });
    }));
    assert!(result.is_err());
    assert_eq!(DROP_COUNT.load(Ordering::SeqCst), 3);
}

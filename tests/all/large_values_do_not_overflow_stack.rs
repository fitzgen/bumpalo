#![cfg(feature = "emplace")]

use bumpalo::{AllocOrInitError, Bump};

// These tests exercise large values whose initialization must not overflow the stack in release
// builds.

#[allow(dead_code)]
struct LargeStruct {
    small: usize,
    big1: [u8; 100_000],
    big2: [u8; 100_000],
    big3: [u8; 100_000],
}

#[test]
fn emplace_large_array() {
    let b = Bump::new();

    b.emplace().write([4u8; 100_000]);
}

#[test]
fn emplace_large_struct() {
    let b = Bump::new();

    b.emplace().write(LargeStruct {
        small: 1,
        big1: [2; 100_000],
        big2: [3; 100_000],
        big3: [4; 100_000],
    });
}

#[test]
fn emplace_large_tuple() {
    let b = Bump::new();

    b.emplace().write((
        1u32,
        LargeStruct {
            small: 2,
            big1: [3; 100_000],
            big2: [4; 100_000],
            big3: [5; 100_000],
        },
    ));
}

enum LargeEnum {
    Small,
    #[allow(dead_code)]
    Large([u8; 10_000_000]),
}

#[test]
fn emplace_large_enum() {
    let b = Bump::new();

    b.emplace().write(LargeEnum::Small);
}

#[test]
fn try_emplace_large_array() {
    let b = Bump::new();

    b.try_emplace()
        .map(|place| place.write([4u8; 100_000]))
        .unwrap();
}

#[test]
fn try_emplace_large_struct() {
    let b = Bump::new();

    b.try_emplace()
        .map(|place| {
            place.write(LargeStruct {
                small: 1,
                big1: [2; 100_000],
                big2: [3; 100_000],
                big3: [4; 100_000],
            })
        })
        .unwrap();
}

#[test]
fn try_emplace_large_tuple() {
    let b = Bump::new();

    b.try_emplace()
        .map(|place| {
            place.write((
                1u32,
                LargeStruct {
                    small: 2,
                    big1: [3; 100_000],
                    big2: [4; 100_000],
                    big3: [5; 100_000],
                },
            ))
        })
        .unwrap();
}

#[test]
fn try_emplace_large_enum() {
    let b = Bump::new();

    b.try_emplace()
        .map(|place| place.write(LargeEnum::Small))
        .unwrap();
}

#[test]
fn try_emplace_large_array_with_init_error() {
    let b = Bump::new();

    assert!(b
        .try_emplace::<u8>()
        .map_err(AllocOrInitError::Alloc)
        .and_then(|_| Err::<(), _>(AllocOrInitError::Init(())))
        .is_err());
}

#[test]
fn try_emplace_large_struct_with_init_error() {
    let b = Bump::new();

    assert!(b
        .try_emplace::<LargeStruct>()
        .map_err(AllocOrInitError::Alloc)
        .and_then(|_| Err::<LargeStruct, _>(AllocOrInitError::Init(())))
        .is_err());
}

#[test]
fn try_emplace_large_tuple_with_init_error() {
    let b = Bump::new();

    assert!(b
        .try_emplace::<(u32, LargeStruct)>()
        .map_err(AllocOrInitError::Alloc)
        .and_then(|_| Err::<(u32, LargeStruct), _>(AllocOrInitError::Init(())))
        .is_err());
}

#[test]
fn try_emplace_large_enum_with_init_error() {
    let b = Bump::new();

    assert!(b
        .try_emplace::<LargeEnum>()
        .map_err(AllocOrInitError::Alloc)
        .and_then(|_| Err::<LargeEnum, _>(AllocOrInitError::Init(())))
        .is_err());
}

#[test]
fn emplace_large_array_error_value() {
    let b = Bump::new();

    assert!(b
        .emplace()
        .write(Result::<[u8; 100_000], _>::Err(()))
        .is_err());
}

#[test]
fn emplace_large_struct_error_value() {
    let b = Bump::new();

    assert!(b
        .emplace()
        .write(Result::<LargeStruct, _>::Err(()))
        .is_err());
}

#[test]
fn emplace_large_tuple_error_value() {
    let b = Bump::new();

    assert!(b
        .emplace()
        .write(Result::<(u32, LargeStruct), _>::Err(()))
        .is_err());
}

#[test]
fn emplace_large_enum_error_value() {
    let b = Bump::new();

    assert!(b.emplace().write(Result::<LargeEnum, _>::Err(())).is_err());
}

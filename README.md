# `bumpalo`

**A fast bump allocation arena for Rust.**

[![](https://docs.rs/bumpalo/badge.svg)](https://docs.rs/bumpalo/)
[![](https://img.shields.io/crates/v/bumpalo.svg)](https://crates.io/crates/bumpalo)
[![](https://img.shields.io/crates/d/bumpalo.svg)](https://crates.io/crates/bumpalo)
[![Build Status](https://github.com/fitzgen/bumpalo/workflows/Rust/badge.svg)](https://github.com/fitzgen/bumpalo/actions?query=workflow%3ARust)

![](https://github.com/fitzgen/bumpalo/raw/main/bumpalo.png)

### Bump Allocation

Bump allocation is a fast, but limited approach to allocation. We have a chunk
of memory, and we maintain a pointer within that memory. Whenever we allocate an
object, we do a quick check that we have enough capacity left in our chunk to
allocate the object and then update the pointer by the object's size. *That's
it!*

The disadvantage of bump allocation is that there is no general way to
deallocate individual objects or reclaim the memory region for a
no-longer-in-use object.

These trade offs make bump allocation well-suited for *phase-oriented*
allocations. That is, a group of objects that will all be allocated during the
same program phase, used, and then can all be deallocated together as a group.

### Deallocation en Masse, but no `Drop`

To deallocate all the objects in the arena at once, we can simply reset the bump
pointer back to the start of the arena's memory chunk. This makes mass
deallocation *extremely* fast, but allocated objects' [`Drop`] implementations are
not invoked.

> **However:** [`Box<T, &Bump>`][std::boxed::Box] can be used to wrap `T` values
> allocated in the `Bump` arena, and calls `T`'s `Drop` implementation when the
> `Box<T>` wrapper goes out of scope.

[`Drop`]: https://doc.rust-lang.org/std/ops/trait.Drop.html
[`std::boxed::Box`]: https://doc.rust-lang.org/std/boxed/struct.Box.html

### What happens when the memory chunk is full?

This implementation will allocate a new memory chunk from the global allocator
and then start bump allocating into this new memory chunk.

### Example: `Allocator` API

`Bump` implements the standard library's [`Allocator`] trait, so it can be used
with allocator-parameterized types like `Vec` and `Box`:

```rust,ignore
use bumpalo::Bump;

// Create a new bump arena.
let bump = Bump::new();

// Create a `Vec` whose elements are allocated within the bump arena.
let mut v = Vec::new_in(&bump);
v.push(0);
v.push(1);
v.push(2);
assert_eq!(&v, [0, 1, 2]);
```

[`Allocator`]: https://doc.rust-lang.org/std/alloc/trait.Allocator.html

### Example: Emplace APIs

The optional `emplace` cargo feature enables APIs that separate allocating space
from initializing it. This can help construct values directly in their final
bump-allocated locations (rather than constructing them on the stack and then
moving them into place), and provides helpers for building values, slices, and
strings inside a `Bump`:

```rust
#[cfg(feature = "emplace")]
{
    use bumpalo::Bump;
    use core::fmt::Write;

    let bump = Bump::new();

    // Emplacing single values.
    let value = bump.emplace().write(42u64);
    assert_eq!(*value, 42);

    // Emplacing slices.
    let mut slice = bump.emplace_slice().write_iter(10..15u64);
    assert_eq!(&*slice, &[10, 11, 12, 13, 14]);

    // Emplacing strings.
    let mut place = bump.emplace_str();
    let who = "World";
    write!(&mut place, "Hello, {who}!")?;
    let s = place.finish();
    assert_eq!(&*s, "Hello, World!");
}
# Ok::<_, core::fmt::Error>(())
```

### `#![no_std]` Support

Bumpalo is a `no_std` crate.

### Minimum Supported Rust Version (MSRV)

This crate is guaranteed to compile on stable Rust **1.100.1** and up. It might
compile with older versions but that may change in any new patch release.

We reserve the right to increment the MSRV on minor releases, however we will
strive to only do it deliberately and for good reasons.

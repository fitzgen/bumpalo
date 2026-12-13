#![cfg_attr(feature = "allocator_api", feature(allocator_api))]

mod alloc_fill;
mod alloc_try_with;
mod alloc_with;
mod allocation_limit;
mod allocator_api;
mod boxed;
#[cfg(feature = "boxed")]
mod boxed_unsize;
mod capacity;
mod check;
mod collect_in;
mod emplace;
mod quickchecks;
mod string;
mod tests;
mod try_alloc_try_with;
mod try_alloc_with;
mod vec;

#[cfg(feature = "serde")]
mod serde;

fn main() {}

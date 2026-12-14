mod allocation_limit;
mod allocator_api;
mod boxed;
mod capacity;
mod check;
mod emplace;
#[cfg(not(debug_assertions))]
mod large_values_do_not_overflow_stack;
mod quickchecks;
mod tests;
mod vec;

fn main() {}

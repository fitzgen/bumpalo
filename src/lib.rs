#![doc = include_str!("../README.md")]
#![deny(missing_debug_implementations)]
#![deny(missing_docs)]
#![cfg_attr(not(feature = "std"), no_std)]

#[doc(hidden)]
extern crate alloc;

mod builder;
mod bump;
mod chunk;
#[cfg(feature = "emplace")]
mod emplace;
mod error;
mod utils;

pub use builder::BumpBuilder;
pub use bump::{Bump, RawCheckpoint};
pub use chunk::{ChunkIter, ChunkRawIter};
#[cfg(feature = "emplace")]
pub use emplace::{Emplace, EmplaceSlice, EmplaceStr};
pub use error::AllocOrInitError;

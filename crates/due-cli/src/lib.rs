//! Shared types and compatibility exports for Due.
//!
//! New Rust consumers can depend on the `due-core` crate directly.

#[doc(hidden)]
pub use due_core::diagnostics;
pub use due_core::{result, types};

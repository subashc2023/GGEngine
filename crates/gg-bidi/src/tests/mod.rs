//! The crate's tests: its tables against Unicode's files, Unicode's conformance tests, small cases
//! of paragraphs and script runs, and inputs that must not panic.
//!
//! The allocations are counted apart, in `tests/allocations.rs`, which installs its own allocator.

mod conformance;
mod paragraphs;
mod robust;
mod scripts;
mod tables;
mod ucd;

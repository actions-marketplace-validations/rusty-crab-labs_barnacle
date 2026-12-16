//! Pure parsers and data models for CI test reports, code coverage, and
//! workflow job timings. Nothing in this crate performs network I/O,
//! filesystem I/O, or Markdown rendering.

pub mod cargo_test;
pub mod coverage;
pub mod detect;
mod error;
pub mod github_jobs;
pub mod junit;
pub mod model;

pub use error::{Error, Result};

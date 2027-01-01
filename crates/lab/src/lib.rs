//! Parts of the test stand that tests of other crates use as well.

pub mod fixtures;
pub mod samples;
pub mod synthetic;

/// Any failure of the stand ends in a message for the developer.
pub type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

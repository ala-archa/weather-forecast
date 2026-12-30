//! Adapters that turn external data into records.

mod local;

pub use self::local::{LocalError, LocalItem, LocalSource};

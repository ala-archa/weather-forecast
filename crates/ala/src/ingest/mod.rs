//! Adapters that turn external data into records.

mod decode;
mod demo;
mod local;

pub use self::decode::{DecodeError, Decoder};
pub use self::demo::DemoDecoder;
pub use self::local::{LocalError, LocalItem, LocalSource};

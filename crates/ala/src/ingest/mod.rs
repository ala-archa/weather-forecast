//! Adapters that turn external data into records, and checks of that data.

mod checks;
mod decode;
mod demo;
mod local;

pub use self::checks::{LOOKBACK, Suspicions, check_stuck, check_temperature};
pub use self::decode::{DecodeError, Decoder};
pub use self::demo::DemoDecoder;
pub use self::local::{LocalError, LocalItem, LocalSource};

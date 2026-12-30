use thiserror::Error;

use crate::domain::Message;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("cannot decode: {0}")]
pub struct DecodeError(pub String);

/// Turns the exact bytes of a source into fields.
pub trait Decoder {
    /// Fails as a whole when any part is damaged.
    fn decode(&self, bytes: &[u8]) -> Result<Vec<Message>, DecodeError>;
}

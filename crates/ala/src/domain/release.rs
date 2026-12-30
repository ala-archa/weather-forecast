use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::Origin;
use super::text::is_name;

const STREAM_ID_MAX_LEN: usize = 80;

/// Purpose of a release stream. Data of different modes must never mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Synthetic,
    Shadow,
    Operational,
}

impl Mode {
    /// Invented data belong to the test stand only, and it uses nothing else.
    pub fn accepts(self, origin: Origin) -> bool {
        match self {
            Self::Synthetic => origin == Origin::Demo,
            Self::Shadow | Self::Operational => origin == Origin::Live,
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Synthetic => "synthetic",
            Self::Shadow => "shadow",
            Self::Operational => "operational",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("must be 1 to 80 characters from a-z, A-Z, 0-9, '_', '.', '-'")]
pub struct StreamIdError;

/// Name of the release stream shared by both nodes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StreamId(String);

impl StreamId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for StreamId {
    type Err = StreamIdError;

    fn from_str(text: &str) -> Result<Self, StreamIdError> {
        if is_name(text, STREAM_ID_MAX_LEN, b"_.-") {
            Ok(Self(text.to_owned()))
        } else {
            Err(StreamIdError)
        }
    }
}

impl fmt::Display for StreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_id_follows_the_manifest_pattern() {
        for text in ["a", "compact-shadow-v1", "A_b.9", &"x".repeat(80)] {
            assert_eq!(text.parse::<StreamId>().unwrap().as_str(), text);
        }
        for text in ["", "a b", "a/b", "поток", "a\n", &"x".repeat(81)] {
            assert_eq!(text.parse::<StreamId>(), Err(StreamIdError), "{text:?}");
        }
    }
}

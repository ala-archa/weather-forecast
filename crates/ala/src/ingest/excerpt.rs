use serde::{Deserialize, Serialize};

use super::DecodeError;

/// Values of one model field at the nodes of its geometry, in the same order.
///
/// They are exactly those of the source, in its unit. This is what is kept instead of
/// the field of the whole Earth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Excerpt {
    format: Format,
    /// Largest difference from the values before the source has packed them.
    packing_error: f64,
    values: Vec<Option<f32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Format {
    #[serde(rename = "ala-excerpt-1")]
    V1,
}

impl Excerpt {
    /// Refuses numbers that are not finite, a gap is `None`.
    pub fn new(packing_error: f64, values: Vec<Option<f32>>) -> Result<Self, DecodeError> {
        let excerpt = Self {
            format: Format::V1,
            packing_error,
            values,
        };
        excerpt.checked()
    }

    pub fn packing_error(&self) -> f64 {
        self.packing_error
    }

    pub fn values(&self) -> &[Option<f32>] {
        &self.values
    }

    pub fn encode(&self) -> Result<Vec<u8>, DecodeError> {
        serde_json::to_vec(self).map_err(|error| DecodeError(error.to_string()))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        serde_json::from_slice::<Self>(bytes)
            .map_err(|error| DecodeError(error.to_string()))?
            .checked()
    }

    fn checked(self) -> Result<Self, DecodeError> {
        let is_finite = self.values.iter().flatten().all(|value| value.is_finite());
        if self.packing_error.is_finite() && self.packing_error >= 0.0 && is_finite {
            Ok(self)
        } else {
            Err(DecodeError("a number is not possible".to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_gaps_come_back_unchanged() {
        let mut values = vec![None, Some(0.0), Some(-0.0), Some(f32::MIN_POSITIVE)];
        // Bits of all sizes, the step is a prime.
        values.extend(
            (0..u32::MAX)
                .step_by(1_299_709)
                .map(f32::from_bits)
                .filter(|value| value.is_finite())
                .map(Some),
        );
        let excerpt = Excerpt::new(0.05, values).unwrap();
        let read = Excerpt::decode(&excerpt.encode().unwrap()).unwrap();
        assert_eq!(read.packing_error(), 0.05);
        let bits = |one: &Excerpt| -> Vec<_> {
            one.values()
                .iter()
                .map(|value| value.map(f32::to_bits))
                .collect()
        };
        assert_eq!(bits(&read), bits(&excerpt));
    }

    #[test]
    fn form_of_the_kept_bytes_does_not_change() {
        let excerpt = Excerpt::new(0.5, vec![Some(255.1), None]).unwrap();
        let text = r#"{"format":"ala-excerpt-1","packing_error":0.5,"values":[255.1,null]}"#;
        assert_eq!(excerpt.encode().unwrap(), text.as_bytes());
    }

    #[test]
    fn impossible_numbers_are_refused() {
        for (error, value) in [
            (f64::NAN, 1.0),
            (-0.1, 1.0),
            (0.1, f32::NAN),
            (0.1, f32::INFINITY),
        ] {
            assert!(Excerpt::new(error, vec![Some(value)]).is_err());
        }
        for text in [
            r#"{"format":"ala-excerpt-2","packing_error":0,"values":[]}"#,
            r#"{"format":"ala-excerpt-1","packing_error":0,"values":[1e99]}"#,
            r#"{"format":"ala-excerpt-1","packing_error":0}"#,
        ] {
            assert!(Excerpt::decode(text.as_bytes()).is_err(), "{text}");
        }
    }
}

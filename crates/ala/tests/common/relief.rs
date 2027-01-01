//! Writer of small libraries of the wind over the relief, with known numbers in them. It
//! follows tools/flow/LIBRARY.md and LIBRARY-2.md and not the code that reads them.

use ala::domain::Sha256Digest;
use ala::geo::{CELLS, Grid, SIDE, Zone};

/// Over the plain of the calculation, in metres above sea level.
const PLAIN_M: f64 = 3372.0;
pub const ROUGHNESS_M: f64 = 0.03;

/// What a cell has in one direction: along the wind, to the left of it, the energy of the
/// whirls and the marks.
pub type Parts = (f32, f32, f32, u8);

pub const UNKNOWN: Parts = (f32::NAN, f32::NAN, f32::NAN, 1);

pub struct Library {
    pub grid: Grid,
    pub first_deg: f32,
    /// Degrees of a file of version 2, otherwise it is version 1 with an even step.
    pub uneven: Option<Vec<f32>>,
    /// A state and the parts for every direction.
    pub directions: Vec<(u32, Vec<Parts>)>,
    pub is_trial: bool,
}

impl Library {
    /// So many directions that are the same in all cells.
    pub fn even(grid: Grid, directions: &[Parts]) -> Self {
        let all = |parts: &Parts| (1, vec![*parts; CELLS]);
        Self {
            grid,
            first_deg: 0.0,
            uneven: None,
            directions: directions.iter().map(all).collect(),
            is_trial: false,
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let count = self.directions.len();
        let mut body = Vec::new();
        let even = (0..count).map(|number| self.first_deg + number as f32 * 360.0 / count as f32);
        let degrees = self.uneven.clone().unwrap_or_else(|| even.collect());
        assert_eq!(degrees.len(), count);
        body.extend(degrees.iter().flat_map(|one| one.to_le_bytes()));
        for (state, _) in &self.directions {
            body.extend(state.to_le_bytes());
        }
        let cells = || self.directions.iter().flat_map(|(_, cells)| cells);
        body.extend(cells().flat_map(|one| one.0.to_le_bytes()));
        body.extend(cells().flat_map(|one| one.1.to_le_bytes()));
        body.extend(cells().flat_map(|one| one.2.to_le_bytes()));
        body.extend(cells().map(|one| one.3));

        let mut file = b"ALAFLOW1".to_vec();
        let version = if self.uneven.is_some() { 2 } else { 1 };
        for number in [version, 256, SIDE, SIDE] {
            file.extend(number.to_le_bytes());
        }
        for number in [self.grid.west(), self.grid.north(), 30] {
            file.extend(f64::from(number).to_le_bytes());
        }
        for number in [count as u32, u32::from(self.is_trial)] {
            file.extend(number.to_le_bytes());
        }
        for number in [PLAIN_M, ROUGHNESS_M, 0.0159, 30.0] {
            file.extend(number.to_le_bytes());
        }
        // Of the ground and of the zone, the first one is not named.
        let zone = self.grid.zone();
        let zone = if zone == Zone::DEFAULT {
            0
        } else {
            zone.epsg()
        };
        for number in [1, zone] {
            file.extend(number.to_le_bytes());
        }
        file.extend([7; 32]);
        let digest = Sha256Digest::of(&body).to_string();
        let digits = digest.as_bytes().as_chunks::<2>().0.iter();
        let digits = digits.map(|pair| str::from_utf8(pair).unwrap());
        file.extend(digits.map(|pair| u8::from_str_radix(pair, 16).unwrap()));
        file.resize(256, 0);
        file.extend(body);
        file
    }
}

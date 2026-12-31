use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::Sha256Digest;

const LAT_LIMIT: f64 = 90.0;
const LON_LIMIT: f64 = 180.0;
/// Heights that a model surface can have on the Earth.
const LOWEST_M: f64 = -500.0;
const HIGHEST_M: f64 = 9000.0;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("geometry of a field is wrong: {0}")]
pub struct GeometryError(&'static str);

/// Node of the native grid and the model surface below it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceNode {
    pub index: u32,
    pub lat: f64,
    pub lon: f64,
    /// Absent when the source does not tell it, as GEFS does.
    pub surface_m: Option<f64>,
}

/// What the provider did with the values because of the height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeightCorrection {
    /// They belong to the model surface.
    None,
    Applied,
    Unknown,
}

/// Nodes of a field and the height that its values belong to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawGeometry")]
pub struct Geometry {
    nodes: Vec<SurfaceNode>,
    correction: HeightCorrection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGeometry {
    nodes: Vec<SurfaceNode>,
    correction: HeightCorrection,
}

impl TryFrom<RawGeometry> for Geometry {
    type Error = GeometryError;

    fn try_from(raw: RawGeometry) -> Result<Self, GeometryError> {
        Self::new(raw.nodes, raw.correction)
    }
}

impl Geometry {
    /// Takes the nodes in the order of their indexes, so that the same ones always give
    /// the same digests.
    pub fn new(
        nodes: Vec<SurfaceNode>,
        correction: HeightCorrection,
    ) -> Result<Self, GeometryError> {
        let is_within = |value: f64, limit: f64| (-limit..=limit).contains(&value);
        let problem = if nodes.is_empty() {
            "there are no nodes"
        } else if !nodes.windows(2).all(|pair| pair[0].index < pair[1].index) {
            "nodes are repeated or out of order"
        } else if !nodes
            .iter()
            .all(|node| is_within(node.lat, LAT_LIMIT) && is_within(node.lon, LON_LIMIT))
        {
            "a node is not on the Earth"
        } else if !nodes
            .iter()
            .filter_map(|node| node.surface_m)
            .all(|height| (LOWEST_M..=HIGHEST_M).contains(&height))
        {
            "a height is impossible"
        } else {
            return Ok(Self { nodes, correction });
        };
        Err(GeometryError(problem))
    }

    pub fn nodes(&self) -> &[SurfaceNode] {
        &self.nodes
    }

    /// The node with the shortest way along the surface of the Earth.
    pub fn nearest(&self, lat: f64, lon: f64) -> Option<&SurfaceNode> {
        let distance = |node: &&SurfaceNode| {
            let half = |from: f64, to: f64| ((to - from).to_radians() / 2.0).sin().powi(2);
            let scale = lat.to_radians().cos() * node.lat.to_radians().cos();
            // Haversine of the angle, it grows together with the angle.
            half(lat, node.lat) + scale * half(lon, node.lon)
        };
        self.nodes
            .iter()
            .min_by(|one, other| distance(one).total_cmp(&distance(other)))
    }

    pub fn correction(&self) -> HeightCorrection {
        self.correction
    }

    /// Whether the values may still be moved to another height. After an unknown
    /// correction ours could be the second one.
    pub fn allows_correction(&self) -> bool {
        self.correction == HeightCorrection::None
    }

    /// Identity of the places alone, it does not depend on the heights.
    pub fn place(&self) -> Sha256Digest {
        Sha256Digest::of(self.places().as_bytes())
    }

    /// Identity of everything, a new model surface gives another one.
    pub fn id(&self) -> Sha256Digest {
        // Written out by hand: a renamed field of the code must not change it.
        let mut text = self.places();
        for node in &self.nodes {
            text += &match node.surface_m {
                Some(height) => format!("{height}\n"),
                None => "unknown\n".to_owned(),
            };
        }
        text += match self.correction {
            HeightCorrection::None => "values of the model surface",
            HeightCorrection::Applied => "corrected values",
            HeightCorrection::Unknown => "unknown correction",
        };
        Sha256Digest::of(text.as_bytes())
    }

    fn places(&self) -> String {
        self.nodes
            .iter()
            .map(|node| format!("{} {} {}\n", node.index, node.lat, node.lon))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(index: u32) -> SurfaceNode {
        SurfaceNode {
            index,
            lat: 42.5,
            lon: 74.5 + f64::from(index) / 8.0,
            surface_m: Some(3205.0),
        }
    }

    fn raw(nodes: Vec<SurfaceNode>) -> Result<Geometry, GeometryError> {
        Geometry::new(nodes, HeightCorrection::None)
    }

    #[test]
    fn heights_change_the_identity_but_not_the_place() {
        let first = raw(vec![node(0), node(1)]).unwrap();
        let changes: [fn(&mut SurfaceNode); 2] = [
            |one| one.surface_m = Some(3249.0),
            |one| one.surface_m = None,
        ];
        for change in changes {
            let mut nodes = first.nodes().to_vec();
            change(&mut nodes[1]);
            let other = raw(nodes).unwrap();
            assert_ne!(other.id(), first.id());
            assert_eq!(other.place(), first.place());
        }
        let changes: [fn(&mut SurfaceNode); 3] = [
            |one| one.index = 7,
            |one| one.lat = 42.500_000_1,
            |one| one.lon = 74.6,
        ];
        for change in changes {
            let mut nodes = first.nodes().to_vec();
            change(&mut nodes[1]);
            let other = raw(nodes).unwrap();
            assert_ne!(other.id(), first.id());
            assert_ne!(other.place(), first.place());
        }
    }

    #[test]
    fn nearest_node_is_that_of_the_shortest_way() {
        let at = |index, lat, lon| SurfaceNode {
            index,
            lat,
            lon,
            surface_m: None,
        };
        // A degree of longitude is short in the north, and 180 degrees are one meridian.
        let nodes = vec![
            at(0, 60.0, 10.0),
            at(1, 61.2, 8.0),
            at(2, 0.0, 179.9),
            at(3, 0.0, 178.0),
        ];
        let geometry = raw(nodes).unwrap();
        for (lat, lon, index) in [(60.0, 8.2, 0), (61.0, 8.0, 1), (0.0, -179.9, 2)] {
            assert_eq!(geometry.nearest(lat, lon).unwrap().index, index);
        }
    }

    #[test]
    fn only_untouched_values_may_be_corrected() {
        let ids: Vec<_> = [
            (HeightCorrection::None, true),
            (HeightCorrection::Applied, false),
            (HeightCorrection::Unknown, false),
        ]
        .into_iter()
        .map(|(correction, is_allowed)| {
            let one = Geometry::new(vec![node(0)], correction).unwrap();
            assert_eq!(one.allows_correction(), is_allowed);
            one.id()
        })
        .collect();
        assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2]);
    }

    #[test]
    fn wrong_nodes_are_refused() {
        let with = |change: fn(&mut SurfaceNode)| {
            let mut one = node(0);
            change(&mut one);
            vec![one]
        };
        for nodes in [
            Vec::new(),
            vec![node(1), node(1)],
            vec![node(1), node(0)],
            with(|one| one.lat = 90.1),
            with(|one| one.lon = 254.5),
            with(|one| one.lat = f64::NAN),
            with(|one| one.surface_m = Some(f64::NAN)),
            with(|one| one.surface_m = Some(31_430.0)),
        ] {
            assert!(raw(nodes.clone()).is_err(), "{nodes:?}");
        }
        // What is read back is checked as well.
        let text = r#"{"nodes":[],"correction":"none"}"#;
        assert!(serde_json::from_str::<Geometry>(text).is_err());
    }
}

//! Weights with which the nodes of a model stand for a place between them.

use super::{LonLat, ProjectionError, Utm, Zone};

/// Difference in degrees between equal coordinates of a regular grid.
const SAME_DEG: f64 = 1e-6;
/// Of the squares of distances, when they are counted in steps of the mesh.
const ROUNDING: f64 = 1e-9;

/// How the nodes lie.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Layout {
    /// On whole steps of the latitude and of the longitude.
    Regular { step_deg: f64 },
    /// Anywhere, they are joined into the triangles of Delaunay. The step is the usual
    /// distance between neighbours.
    Scattered { step_m: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    Bilinear,
    Triangle,
    /// The place is not among the nodes, the closest one stands for it.
    Nearest,
}

/// Nodes around a place with their weights, the sum of which is 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stencil {
    nodes: [(usize, f64); 4],
    pub fit: Fit,
}

impl Stencil {
    fn new(nodes: &[(usize, f64)], fit: Fit) -> Self {
        let mut stencil = Self {
            nodes: [(0, 0.0); 4],
            fit,
        };
        for (slot, node) in stencil.nodes.iter_mut().zip(nodes) {
            *slot = *node;
        }
        stencil
    }

    /// Positions of the nodes that matter, always in the same order.
    pub fn nodes(&self) -> impl Iterator<Item = (usize, f64)> {
        self.nodes.into_iter().filter(|(_, weight)| *weight > 0.0)
    }
}

/// Nodes of one model in the order of their numbers.
#[derive(Debug, Clone)]
pub struct Mesh {
    layout: Layout,
    nodes: Vec<LonLat>,
    /// The same in metres of one zone, empty when the grid is regular.
    flat: Vec<Utm>,
}

impl Mesh {
    pub fn new(layout: Layout, nodes: Vec<LonLat>) -> Result<Self, ProjectionError> {
        let flat = match (layout, nodes.first()) {
            (Layout::Scattered { .. }, Some(first)) => {
                // Only the distances matter, so it need not be the zone of the product.
                let zone = Zone::containing(first.lon);
                let flat = nodes.iter().map(|node| node.in_mesh(zone));
                flat.collect::<Result<_, _>>()?
            }
            _ => Vec::new(),
        };
        Ok(Self {
            layout,
            nodes,
            flat,
        })
    }

    pub fn nodes(&self) -> &[LonLat] {
        &self.nodes
    }

    /// `None` when the nodes say nothing about the place.
    pub fn stencil(&self, place: LonLat) -> Option<Stencil> {
        match self.layout {
            Layout::Regular { step_deg } => self.bilinear(place, step_deg),
            Layout::Scattered { step_m } => {
                let zone = self.flat.first()?.zone;
                self.triangle(place.in_mesh(zone).ok()?, step_m)
            }
        }
    }

    fn bilinear(&self, place: LonLat, step: f64) -> Option<Stencil> {
        let (row, col) = ((place.lat / step).floor(), (place.lon / step).floor());
        let (up, right) = (place.lat / step - row, place.lon / step - col);
        let corners = [
            (row, col, (1.0 - up) * (1.0 - right)),
            (row, col + 1.0, (1.0 - up) * right),
            (row + 1.0, col, up * (1.0 - right)),
            (row + 1.0, col + 1.0, up * right),
        ];
        let mut nodes = [(0, 0.0); 4];
        for (slot, (row, col, weight)) in nodes.iter_mut().zip(corners) {
            if weight > 0.0 {
                let is_here = |node: &LonLat| {
                    (node.lat - row * step).abs() < SAME_DEG
                        && (node.lon - col * step).abs() < SAME_DEG
                };
                *slot = (self.nodes.iter().position(is_here)?, weight);
            }
        }
        Some(Stencil::new(&nodes, Fit::Bilinear))
    }

    /// Finds the triangle of Delaunay around a place without building the others.
    ///
    /// Lifted by the square of the distance, the triangles are the lowest surface over
    /// the nodes. From any triangle around the place each step goes to a lower one.
    fn triangle(&self, place: Utm, step: f64) -> Option<Stencil> {
        // From the place, in steps.
        let points: Vec<Point> = self
            .flat
            .iter()
            .map(|node| {
                let (x, y) = (node.east - place.east, node.north - place.north);
                (x / step, y / step)
            })
            .collect();
        let numbers = || 0..points.len();
        let nearest = numbers().min_by(|&a, &b| square(points[a]).total_cmp(&square(points[b])))?;
        let from = points[nearest];
        if square(from) == 0.0 {
            return Some(Stencil::new(&[(nearest, 1.0)], Fit::Triangle));
        }
        let around = |node: usize| {
            let to = points[node];
            cross(from, to).atan2(from.0 * to.0 + from.1 * to.1)
        };
        let left = numbers().max_by(|&a, &b| around(a).total_cmp(&around(b)))?;
        let right = numbers().min_by(|&a, &b| around(a).total_cmp(&around(b)))?;
        let mut corners = [nearest, left, right];
        let is_inside = around(left) > 0.0
            && around(right) < 0.0
            && around(left) - around(right) >= std::f64::consts::PI;
        let Some(mut weights) =
            barycentric(corners.map(|one| points[one]), (0.0, 0.0)).filter(|_| is_inside)
        else {
            let stencil = Stencil::new(&[(nearest, 1.0)], Fit::Nearest);
            return (square(from) <= 1.0).then_some(stencil);
        };
        // Enough for any mesh, only rounding could make it go in a circle.
        for _ in 0..4 * points.len() {
            let Some(next) = lower(&points, corners) else {
                break;
            };
            // The new node takes the place of one corner, the place stays inside.
            let replaced = (0..3).filter_map(|corner| {
                let mut corners = corners;
                corners[corner] = next;
                let weights = barycentric(corners.map(|one| points[one]), (0.0, 0.0))?;
                Some((corners, weights))
            });
            let least = |weights: &[f64; 3]| weights.iter().copied().fold(f64::INFINITY, f64::min);
            (corners, weights) =
                replaced.max_by(|(_, one), (_, other)| least(one).total_cmp(&least(other)))?;
        }
        let mut nodes = [0, 1, 2].map(|corner| (corners[corner], weights[corner].max(0.0)));
        nodes.sort_by_key(|(node, _)| *node);
        Some(Stencil::new(&nodes, Fit::Triangle))
    }
}

type Point = (f64, f64);

/// Node that has to replace a corner of the triangle: the one that lies deepest inside
/// of its circle. Of four nodes on one circle those with the smallest numbers are joined.
fn lower(points: &[Point], corners: [usize; 3]) -> Option<usize> {
    let triangle = corners.map(|one| points[one]);
    let depth = |node: usize| {
        let shares = barycentric(triangle, points[node])?;
        let plane: f64 = (0..3).map(|one| shares[one] * square(triangle[one])).sum();
        let depth = plane - square(points[node]);
        let rounding = ROUNDING * (1.0 + square(points[node]));
        let is_first = || {
            // The corner on the other side of the common edge.
            let across = (0..3).find(|&one| shares[one] < 0.0)?;
            let pair = |a: usize, b: usize| (a.min(b), a.max(b));
            let edge = pair(corners[(across + 1) % 3], corners[(across + 2) % 3]);
            Some(pair(corners[across], node) < edge)
        };
        let is_lower = depth > rounding || (depth > -rounding && is_first() == Some(true));
        is_lower.then_some((node, depth))
    };
    let others = (0..points.len()).filter(|node| !corners.contains(node));
    let lower = others.filter_map(depth);
    let (node, _) = lower.max_by(|(_, one), (_, other)| one.total_cmp(other))?;
    Some(node)
}

/// Shares of the corners in a point, negative on the other side of an edge.
fn barycentric(corners: [Point; 3], point: Point) -> Option<[f64; 3]> {
    let [a, b, c] = corners.map(|corner| (corner.0 - point.0, corner.1 - point.1));
    let areas = [cross(b, c), cross(c, a), cross(a, b)];
    let whole: f64 = areas.iter().sum();
    let shares = areas.map(|area| area / whole);
    shares
        .iter()
        .all(|share| share.is_finite())
        .then_some(shares)
}

fn cross(one: Point, other: Point) -> f64 {
    one.0 * other.1 - one.1 * other.0
}

fn square(point: Point) -> f64 {
    point.0 * point.0 + point.1 * point.1
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f64 = 1000.0;

    fn regular(places: &[(f64, f64)]) -> Mesh {
        let nodes = places.iter().map(|&(lat, lon)| LonLat { lon, lat });
        Mesh::new(Layout::Regular { step_deg: 0.25 }, nodes.collect()).unwrap()
    }

    /// Nodes in metres from the corner of the area.
    fn scattered(places: &[(f64, f64)]) -> Mesh {
        let flat = places.iter().map(|&(x, y)| metres(x, y));
        Mesh {
            layout: Layout::Scattered { step_m: STEP },
            nodes: Vec::new(),
            flat: flat.collect(),
        }
    }

    fn metres(x: f64, y: f64) -> Utm {
        Utm {
            zone: Zone::DEFAULT,
            east: 460_000.0 + x,
            north: 4_700_000.0 + y,
        }
    }

    fn weights(stencil: Stencil) -> Vec<(usize, f64)> {
        let rounded = |weight: f64| (weight * 1e6).round() / 1e6;
        let nodes = stencil.nodes();
        nodes
            .map(|(node, weight)| (node, rounded(weight)))
            .collect()
    }

    #[test]
    fn four_nodes_of_a_regular_grid_are_weighted_by_closeness() {
        let square = [(42.5, 74.5), (42.5, 74.75), (42.75, 74.5), (42.75, 74.75)];
        let mesh = regular(&square);
        let at = |lat, lon| mesh.stencil(LonLat { lon, lat });
        let found = at(42.5625, 74.625).unwrap();
        assert_eq!(found.fit, Fit::Bilinear);
        assert_eq!(
            weights(found),
            [(0, 0.375), (1, 0.375), (2, 0.125), (3, 0.125)]
        );
        // Nodes without weight are not needed.
        assert_eq!(weights(at(42.75, 74.75).unwrap()), [(3, 1.0)]);
        assert_eq!(at(42.6, 74.8), None);
        assert_eq!(
            regular(&square[1..]).stencil(LonLat {
                lon: 74.6,
                lat: 42.6
            }),
            None
        );
    }

    #[test]
    fn triangle_is_the_one_with_an_empty_circle() {
        // The far node could make a triangle too, but another node is in its circle.
        let mesh = scattered(&[(0.0, 0.0), (1000.0, 0.0), (0.0, 1000.0), (5000.0, 5000.0)]);
        let found = mesh.triangle(metres(200.0, 300.0), STEP).unwrap();
        assert_eq!(found.fit, Fit::Triangle);
        assert_eq!(weights(found), [(0, 0.5), (1, 0.2), (2, 0.3)]);
        let node = mesh.triangle(metres(1000.0, 0.0), STEP).unwrap();
        assert_eq!(weights(node), [(1, 1.0)]);
    }

    #[test]
    fn of_equal_diagonals_the_one_with_the_first_numbers_is_taken() {
        // Always the same square, but its corners have other numbers.
        for (corners, expected) in [
            // The diagonal 0-2 is before 1-3.
            (
                [(0.0, 0.0), (1000.0, 0.0), (1000.0, 1000.0), (0.0, 1000.0)],
                [(0, 0.7), (1, 0.1), (2, 0.2)],
            ),
            // Now 0-1 is before 2-3.
            (
                [(1000.0, 0.0), (0.0, 1000.0), (0.0, 0.0), (1000.0, 1000.0)],
                [(0, 0.3), (1, 0.2), (2, 0.5)],
            ),
        ] {
            let found = scattered(&corners).triangle(metres(300.0, 200.0), STEP);
            assert_eq!(weights(found.unwrap()), expected);
        }
    }

    #[test]
    fn outside_only_a_close_node_may_stand_for_a_place() {
        let mesh = scattered(&[(0.0, 0.0), (1000.0, 0.0), (0.0, 1000.0)]);
        let near = mesh.triangle(metres(-600.0, -800.0), STEP).unwrap();
        assert_eq!((near.fit, weights(near)), (Fit::Nearest, vec![(0, 1.0)]));
        assert_eq!(mesh.triangle(metres(-600.1, -800.0), STEP), None);
        assert_eq!(scattered(&[]).triangle(metres(0.0, 0.0), STEP), None);
    }

    #[test]
    fn every_triangle_is_that_of_delaunay() {
        let mut seed = 7_u64;
        let mut random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as f64 / (1_u64 << 31) as f64
        };
        let nodes: Vec<_> = (0..60)
            .map(|_| (random() * 8000.0, random() * 8000.0))
            .collect();
        let mesh = scattered(&nodes);
        let mut inside = 0;
        for _ in 0..2000 {
            let place = (random() * 8000.0, random() * 8000.0);
            let Some(found) = mesh.triangle(metres(place.0, place.1), STEP) else {
                continue;
            };
            if found.fit != Fit::Triangle {
                continue;
            }
            inside += 1;
            let around = |axis: fn(&(f64, f64)) -> f64| {
                let parts = found
                    .nodes()
                    .map(|(node, weight)| weight * axis(&nodes[node]));
                parts.sum::<f64>()
            };
            assert!((around(|node| node.0) - place.0).abs() < 1e-5);
            assert!((around(|node| node.1) - place.1).abs() < 1e-5);
            // The circle through the corners is empty.
            let corners: Vec<_> = found.nodes().map(|(node, _)| nodes[node]).collect();
            let [a, b, c] = corners[..] else {
                panic!("{corners:?}");
            };
            let (b, c) = ((b.0 - a.0, b.1 - a.1), (c.0 - a.0, c.1 - a.1));
            let double = 2.0 * cross(b, c);
            let centre = (
                a.0 + (c.1 * square(b) - b.1 * square(c)) / double,
                a.1 + (b.0 * square(c) - c.0 * square(b)) / double,
            );
            let distance = |node: &(f64, f64)| (node.0 - centre.0).hypot(node.1 - centre.1);
            let radius = distance(&a);
            assert!(nodes.iter().all(|node| distance(node) >= radius - 1e-3));
        }
        assert!(inside > 1500, "{inside}");
    }
}

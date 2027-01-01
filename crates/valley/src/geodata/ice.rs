//! Share of ice in every cell, from the outlines of glaciers.

use ala::geo::{Grid, PIXEL_M, SIDE, Utm};

use super::outlines::Glacier;
use super::place;

/// Points along one side of a cell, in the middles of equal parts.
const PARTS: usize = 10;
const STEP_M: f64 = PIXEL_M as f64 / PARTS as f64;

/// Ice as it was when the outlines were drawn, not as it is now.
#[derive(Debug)]
pub struct Ice {
    /// Percent of the cell, always a whole number as there are 100 points in it.
    pub shares: Vec<u8>,
    /// Day of the oldest outline that covers a part of the cell.
    pub seen: Vec<Option<String>>,
    /// Days of the outlines that cover at least one point of the grid.
    pub days: Vec<String>,
}

impl Ice {
    /// Covers the grid with as many cells around it as asked.
    pub fn cover(grid: Grid, halo: u32, glaciers: &[Glacier]) -> Self {
        let side = (SIDE + 2 * halo) as usize;
        let line = side * PARTS;
        let corner = place(grid, halo, 0.0, 0.0);
        let mut covered = vec![false; line * line];
        let mut seen = vec![None; side * side];
        let mut days = Vec::new();
        for glacier in glaciers {
            let mut is_here = false;
            let own = glacier.day.as_str();
            for polygon in &glacier.polygons {
                fill(corner, line, polygon, |row, col| {
                    if let Some(point) = covered.get_mut(row * line + col) {
                        *point = true;
                    }
                    if let Some(day) = seen.get_mut(row / PARTS * side + col / PARTS) {
                        // Outlines of different age meet in a few cells, the older one is told.
                        let oldest = day.take().map_or(own, |day: &str| day.min(own));
                        *day = Some(oldest);
                    }
                    is_here = true;
                });
            }
            if is_here {
                days.push(glacier.day.clone());
            }
        }
        // A point below two glaciers counts once.
        let mut shares = vec![0; side * side];
        for (row, points) in covered.chunks(line).enumerate() {
            for (col, points) in points.chunks(PARTS).enumerate() {
                let count = points.iter().filter(|point| **point).count() as u8;
                if let Some(share) = shares.get_mut(row / PARTS * side + col) {
                    *share += count;
                }
            }
        }
        let seen = seen.into_iter().map(|day| day.map(str::to_owned));
        Self {
            shares,
            seen: seen.collect(),
            days,
        }
    }
}

/// Tells rows and columns of the points inside of a polygon, its inner rings are holes.
fn fill(corner: Utm, side: usize, rings: &[Vec<Utm>], mut mark: impl FnMut(usize, usize)) {
    for row in 0..side {
        let y = corner.north - (row as f64 + 0.5) * STEP_M;
        let mut crossings: Vec<f64> = Vec::new();
        for ring in rings {
            let ends = ring.iter().skip(1).chain(ring.first());
            for (from, to) in ring.iter().zip(ends) {
                // An end belongs to the edge above it, so a corner is met once.
                if (from.north > y) != (to.north > y) {
                    let part = (y - from.north) / (to.north - from.north);
                    crossings.push(from.east + part * (to.east - from.east));
                }
            }
        }
        crossings.sort_by(f64::total_cmp);
        for pair in crossings.as_chunks::<2>().0 {
            // The first point at the crossing or to the east of it.
            let point = |east: f64| {
                let steps = ((east - corner.east) / STEP_M - 0.5).ceil();
                steps.clamp(0.0, side as f64) as usize
            };
            for col in point(pair[0])..point(pair[1]) {
                mark(row, col);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    // Clippy exempts only test functions, not the helpers they share.
    #![allow(clippy::unwrap_used)]

    use std::path::Path;

    use ala::geo::Zone;

    use super::super::raster::Raster;
    use super::super::{GLACIERS, SURFACE, WGS84_EPSG};
    use super::*;

    const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../geo/data");
    const SPECIFIED: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../doc/ala-archa-rust-spec-v1.0/geo/data"
    );

    const SPECIFIED_SIDE: usize = 167;
    /// Outlines that touch the area, and those of them with the oldest day.
    const DAYS: usize = 25;
    const OLD_DAYS: usize = 5;

    fn grid() -> Grid {
        Grid::new(Zone::DEFAULT, 459_531, 4_710_825)
    }

    /// Ring from metres to the east and to the south of the corner of the grid.
    fn ring(corners: &[(f64, f64)]) -> Vec<Utm> {
        let place = |(east, south): &(f64, f64)| Utm {
            zone: Zone::DEFAULT,
            east: 459_531.0 + east,
            north: 4_710_825.0 - south,
        };
        corners.iter().map(place).collect()
    }

    fn square(west: f64, north: f64, side: f64) -> Vec<Utm> {
        let (east, south) = (west + side, north + side);
        ring(&[(west, north), (east, north), (east, south), (west, south)])
    }

    fn cover(polygons: Vec<Vec<Vec<Utm>>>) -> Ice {
        let day = "2002-07-10".to_owned();
        Ice::cover(grid(), 0, &[Glacier { day, polygons }])
    }

    /// Every cell of both areas of the specification has the share that it has there. These
    /// areas are smaller, so each is a part of an area of ours that begins at its corner.
    #[test]
    fn shares_are_those_of_the_reference() {
        let dir = Path::new(DATA);
        let surface = Raster::read(&dir.join(SURFACE), WGS84_EPSG);
        let glaciers =
            Glacier::read_all(&dir.join(GLACIERS), &surface.unwrap(), Zone::DEFAULT).unwrap();
        for (name, grid) in [
            (
                "compact_glacier.u8",
                Grid::new(Zone::DEFAULT, 460_551, 4_709_805),
            ),
            (
                "glacier_fraction.u8",
                Grid::new(Zone::DEFAULT, 458_811, 4_711_785),
            ),
        ] {
            let ice = Ice::cover(grid, 0, &glaciers);
            let reference = std::fs::read(Path::new(SPECIFIED).join(name)).unwrap();
            assert_eq!(reference.len(), SPECIFIED_SIDE * SPECIFIED_SIDE);
            let rows = ice.shares.chunks(SIDE as usize).take(SPECIFIED_SIDE);
            let shares = rows.flat_map(|row| &row[..SPECIFIED_SIDE]);
            let differ = shares.zip(&reference);
            let differ: Vec<_> = differ.filter(|(one, other)| one != other).collect();
            assert!(differ.is_empty(), "{name}: {} {differ:?}", differ.len());
            let is_dated = |(share, day): (&u8, &Option<String>)| (*share > 0) == day.is_some();
            assert!(ice.shares.iter().zip(&ice.seen).all(is_dated), "{name}");
        }

        let ice = Ice::cover(grid(), 0, &glaciers);
        let prepared = std::fs::read(dir.join("area7_glacier.u8")).unwrap();
        assert!(ice.shares == prepared);
        assert_eq!(ice.days.len(), DAYS);
        let is_old = |day: &&String| day.as_str() == "1994-09-01";
        assert_eq!(ice.days.iter().filter(is_old).count(), OLD_DAYS);
    }

    #[test]
    fn part_of_a_cell_is_counted() {
        // 12 of 30 metres in both directions, in the second row and the third column.
        let ice = cover(vec![vec![square(60.0, 30.0, 12.0)]]);
        let second = SIDE as usize + 2;
        assert_eq!(ice.shares[second], 16);
        assert_eq!(
            ice.shares
                .iter()
                .map(|share| u32::from(*share))
                .sum::<u32>(),
            16
        );
        assert_eq!(ice.days.len(), 1);
    }

    /// The middle corners lie on a line of points, each has to be met once.
    #[test]
    fn corner_on_a_line_of_points() {
        let diamond = ring(&[(15.0, 0.0), (30.0, 16.5), (15.0, 30.0), (0.0, 16.5)]);
        let shares = cover(vec![vec![diamond]]).shares;
        assert_eq!(shares[0], 50);
        assert!(shares[1..].iter().all(|share| *share == 0));
    }

    #[test]
    fn cell_has_the_day_of_its_oldest_outline() {
        let glacier = |day: &str, west| Glacier {
            day: day.to_owned(),
            polygons: vec![vec![square(west, 0.0, 30.0)]],
        };
        let glaciers = [
            glacier("2002-07-10", 0.0),
            glacier("1994-09-01", 15.0),
            glacier("2013-01-01", 30.0),
        ];
        let ice = Ice::cover(grid(), 0, &glaciers);
        assert_eq!(ice.seen[0].as_deref(), Some("1994-09-01"));
        assert_eq!(ice.seen[1].as_deref(), Some("1994-09-01"));
        assert_eq!(ice.seen[2], None);
        assert_eq!(ice.shares[..3], [100, 100, 0]);
    }

    #[test]
    fn hole_is_not_ice_and_an_overlap_counts_once() {
        let rock = vec![square(0.0, 0.0, 90.0), square(30.0, 30.0, 30.0)];
        let middle = SIDE as usize + 1;
        assert_eq!(cover(vec![rock.clone()]).shares[middle], 0);
        assert_eq!(cover(vec![rock.clone()]).shares[0], 100);
        // Another polygon may cover the hole.
        let ice = cover(vec![rock, vec![square(15.0, 15.0, 45.0)]]);
        assert_eq!(ice.shares[middle], 100);
        assert_eq!(ice.shares[0], 100);
    }

    #[test]
    fn ice_outside_of_the_grid_is_not_seen() {
        let side = f64::from(SIDE * PIXEL_M);
        let ice = cover(vec![vec![square(-100.0, -100.0, 100.0)]]);
        assert!(ice.days.is_empty());
        let ice = cover(vec![vec![square(side, side, 100.0)]]);
        assert!(ice.days.is_empty());
        let ice = cover(vec![vec![square(-100.0, -100.0, side + 200.0)]]);
        assert!(ice.shares.iter().all(|share| *share == 100));
    }

    #[test]
    fn cells_around_the_grid_do_not_move_it() {
        let polygons = vec![vec![square(-30.0, -60.0, 45.0)]];
        let day = "2002-07-10".to_owned();
        let ice = Ice::cover(grid(), 2, &[Glacier { day, polygons }]);
        let side = SIDE as usize + 4;
        assert_eq!(ice.shares.len(), side * side);
        let known = ice.shares.iter().enumerate().filter(|one| *one.1 > 0);
        // Two rows and one column before the corner of the grid.
        let expected = [(1, 100), (2, 50), (side + 1, 50), (side + 2, 25)];
        assert!(known.eq(expected.iter().map(|(at, share)| (*at, share))));
    }
}

//! How the heights of HMA differ from the other surface.

use serde::Serialize;

use ala::geo::{Heights, PIXEL_M};

use super::hma::{Ground, Source};

/// Ground up to this slope is flat enough: there a shift to the side hardly changes heights.
const FLAT_DEG: f32 = 10.0;
/// Cells on each side of the seam between the tiles, 300 m.
const SEAM_CELLS: usize = 10;
/// Parts along one side of the area with its surroundings. The middle part is inside of the
/// grid.
const PARTS: usize = 3;

/// Metres.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    pub cells: usize,
    pub min: f64,
    pub p05: f64,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

impl Summary {
    fn of(values: impl Iterator<Item = f32>) -> Option<Self> {
        let mut values: Vec<_> = values.map(f64::from).collect();
        values.sort_by(f64::total_cmp);
        let last = values.len().checked_sub(1)?;
        // Between two nearest values, as NumPy does it.
        let at = |share: f64| {
            let place = share * last as f64;
            let low = *values.get(place.floor() as usize)?;
            let high = *values.get(place.ceil() as usize)?;
            let value = low + (high - low) * place.fract();
            Some((value * 100.0).round() / 100.0)
        };
        Some(Self {
            cells: values.len(),
            min: at(0.0)?,
            p05: at(0.05)?,
            p50: at(0.5)?,
            p95: at(0.95)?,
            max: at(1.0)?,
        })
    }
}

/// Differences on stable ground of one tile.
#[derive(Debug, Serialize)]
pub struct Tile {
    pub stable: Option<Summary>,
    pub near_seam: Option<Summary>,
}

/// Differences are heights of HMA minus the other surface. Ground is stable when it is flat
/// and has never been covered by a known glacier.
#[derive(Debug, Serialize)]
pub struct Comparison {
    pub all: Option<Summary>,
    pub stable: Option<Summary>,
    /// Stable ground in equal parts of the area, rows from north to south.
    pub stable_parts: [[Option<Summary>; PARTS]; PARTS],
    pub tiles: [Tile; 2],
    /// Sizes of the false steps, whatever their direction.
    pub step_sizes: Option<Summary>,
    /// Steps as high as a cell is wide, they look like a slope of 45 degrees.
    pub steep_steps: usize,
    /// Step of the height that appears between a cell of HMA and a replaced neighbour.
    #[serde(skip)]
    pub steps: Vec<Option<f32>>,
}

impl Comparison {
    /// Takes cells with the surroundings of the grid, their ice in percent and their tiles.
    pub fn new(cells: &[Ground], surface: &Heights, ice: &[u8], tiles: &[usize]) -> Self {
        let side = cells.len().isqrt();
        let from_hma = |cell: &Ground| match cell.height {
            Some((height, Source::Hma)) => Some(height),
            _ => None,
        };
        let pairs = cells.iter().zip(surface.values());
        let differences: Vec<_> = pairs
            .map(|(cell, surface)| Some(from_hma(cell)? - (*surface)?))
            .collect();
        let slopes = surface.slopes();
        let stable: Vec<_> = differences
            .iter()
            .zip(slopes.iter().zip(ice))
            .map(|(difference, (slope, ice))| {
                let is_stable = *ice == 0 && slope.is_some_and(|slope| slope <= FLAT_DEG);
                difference.filter(|_| is_stable)
            })
            .collect();
        let stable_where = |is_wanted: &dyn Fn(usize) -> bool| {
            let known = stable.iter().enumerate();
            Summary::of(known.filter_map(|(index, one)| one.filter(|_| is_wanted(index))))
        };
        let part = |index: usize| (index / side * PARTS / side, index % side * PARTS / side);
        let is_near_seam = |index: usize| {
            let own = tiles.get(index);
            around(index, side, SEAM_CELLS).any(|other| tiles.get(other) != own)
        };
        let is_in = |tile: usize, index: usize| tiles.get(index) == Some(&tile);

        // A replaced cell does not differ from the other surface at all, so the step is
        // the difference of its neighbour.
        let is_replaced = |index: usize| {
            let height = cells.get(index).and_then(|cell| cell.height);
            matches!(height, Some((_, Source::Glo30)))
        };
        let steps: Vec<_> = differences
            .iter()
            .enumerate()
            .map(|(index, one)| one.filter(|_| around(index, side, 1).any(is_replaced)))
            .collect();
        let sizes = || steps.iter().flatten().map(|step| step.abs());
        Self {
            all: Summary::of(differences.iter().flatten().copied()),
            stable: stable_where(&|_| true),
            stable_parts: std::array::from_fn(|row| {
                std::array::from_fn(|col| stable_where(&|index| part(index) == (row, col)))
            }),
            tiles: std::array::from_fn(|tile| Tile {
                stable: stable_where(&|index| is_in(tile, index)),
                near_seam: stable_where(&|index| is_in(tile, index) && is_near_seam(index)),
            }),
            step_sizes: Summary::of(sizes()),
            steep_steps: sizes().filter(|step| *step >= PIXEL_M as f32).count(),
            steps,
        }
    }
}

/// Cells to the north, south, west and east at the given distance.
fn around(index: usize, side: usize, distance: usize) -> impl Iterator<Item = usize> {
    let (row, col) = (index / side, index % side);
    let steps = move |one: usize| [one.checked_sub(distance), Some(one + distance)];
    let rows = steps(row).into_iter().map(move |row| (row, Some(col)));
    let cols = steps(col).into_iter().map(move |col| (Some(row), col));
    let is_inside = move |one: &usize| *one < side;
    rows.chain(cols)
        .filter_map(move |(row, col)| Some(row.filter(is_inside)? * side + col.filter(is_inside)?))
}

#[cfg(test)]
mod tests {
    // Clippy exempts only test functions, not the helpers they share.
    #![allow(clippy::unwrap_used)]

    use ala::geo::{Grid, SIDE, Zone};

    use super::*;

    const LINE: usize = SIDE as usize;

    fn ground(height: Option<(f32, Source)>) -> Ground {
        Ground {
            height,
            spread: None,
            valid_pct: 0,
        }
    }

    /// Flat ground at 3000 m with the given differences of HMA.
    fn compare(change: impl Fn(&mut [Ground], &mut [u8], &mut [usize])) -> Comparison {
        let count = LINE * LINE;
        let mut cells = vec![ground(Some((3001.0, Source::Hma))); count];
        let (mut ice, mut tiles) = (vec![0; count], vec![0; count]);
        change(&mut cells, &mut ice, &mut tiles);
        let surface = Heights::new(
            Grid::new(Zone::DEFAULT, 459_531, 4_710_825),
            0,
            vec![Some(3000.0); count],
        );
        Comparison::new(&cells, &surface.unwrap(), &ice, &tiles)
    }

    #[test]
    fn summary_is_that_of_numpy() {
        let summary = Summary::of([4.0, 1.0, 3.0, 2.0].into_iter()).unwrap();
        let expected = Summary {
            cells: 4,
            min: 1.0,
            p05: 1.15,
            p50: 2.5,
            p95: 3.85,
            max: 4.0,
        };
        assert_eq!(summary, expected);
        assert_eq!(Summary::of([].into_iter()), None);
    }

    #[test]
    fn ice_and_the_edge_are_not_stable() {
        let found = compare(|_, ice, _| ice[LINE + 1] = 1);
        assert_eq!(found.all.unwrap().cells, LINE * LINE);
        // The slope is not known at the very edge.
        assert_eq!(found.stable.unwrap().cells, (LINE - 2) * (LINE - 2) - 1);
    }

    #[test]
    fn seam_is_looked_at_from_both_sides() {
        let found = compare(|cells, _, tiles| {
            for (index, (cell, tile)) in cells.iter_mut().zip(tiles).enumerate() {
                if index % LINE >= 60 {
                    *tile = 1;
                    cell.height = Some((3005.0, Source::Hma));
                }
            }
        });
        let west = found.tiles[0].stable.as_ref().unwrap();
        assert_eq!(west.cells, 59 * (LINE - 2));
        let near = found.tiles.map(|tile| tile.near_seam.unwrap());
        assert_eq!([near[0].p50, near[1].p50], [1.0, 5.0]);
        assert!(near.iter().all(|one| one.cells == 10 * (LINE - 2)));
        // The area is split in the same way, 55 or 56 cells in a part.
        let west_and_east = [0, 2].map(|col| found.stable_parts[1][col].as_ref().unwrap().p50);
        assert_eq!(west_and_east, [1.0, 5.0]);
    }

    #[test]
    fn step_belongs_to_the_neighbours_of_a_replaced_cell() {
        let middle = 80 * LINE + 80;
        let found = compare(|cells, _, _| {
            cells[middle].height = Some((3000.0, Source::Glo30));
            cells[middle + 1].height = Some((2960.0, Source::Hma));
            // Nothing is known here, so there is no step either.
            cells[0].height = None;
        });
        let mut expected = vec![None; LINE * LINE];
        for index in [middle - LINE, middle + LINE, middle - 1] {
            expected[index] = Some(1.0);
        }
        expected[middle + 1] = Some(-40.0);
        assert_eq!(found.steps, expected);
        assert_eq!(found.steep_steps, 1);
        assert_eq!(found.step_sizes.unwrap().max, 40.0);
    }
}

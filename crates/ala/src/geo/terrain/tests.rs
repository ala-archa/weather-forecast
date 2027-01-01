// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used)]

use super::*;
use crate::geo::Zone;

const HALO: u32 = SIDE;

fn grid() -> Grid {
    Grid::new(Zone::DEFAULT, 459_531, 4_710_825)
}

/// Ground whose height depends on metres to the east and to the north of the middle cell,
/// along the true directions.
fn ground(height: impl Fn(f64, f64) -> f64) -> Heights {
    let side = SIDE + 2 * HALO;
    let middle = f64::from(side / 2);
    let north = north_on_grid(grid().center(middle_cell())).unwrap();
    let (sin, cos) = north.to_radians().sin_cos();
    let mut values = Vec::new();
    for row in 0..side {
        for col in 0..side {
            let east = (f64::from(col) - middle) * PIXEL;
            let up = (middle - f64::from(row)) * PIXEL;
            let (east, up) = (east * cos - up * sin, east * sin + up * cos);
            values.push(Some(height(east, up) as f32));
        }
    }
    Heights::new(grid(), HALO, values).unwrap()
}

fn middle_cell() -> Cell {
    Cell::new(SIDE / 2, SIDE / 2).unwrap()
}

fn near(found: f32, expected: f32, error: f32) {
    assert!((found - expected).abs() <= error, "{found} {expected}");
}

/// The edge has no neighbours outside, so its slope is not known.
#[test]
fn slopes_are_known_around_the_grid_too() {
    let slopes = ground(|east, _| east * 0.1).slopes();
    let side = (SIDE + 2 * HALO) as usize;
    assert_eq!(slopes.len(), side * side);
    for (index, slope) in slopes.into_iter().enumerate() {
        let is_edge = |place: usize| place == 0 || place == side - 1;
        if is_edge(index / side) || is_edge(index % side) {
            assert_eq!(slope, None);
        } else {
            near(slope.unwrap(), 5.71, 0.02);
        }
    }
}

#[test]
fn flat_ground_has_no_direction_and_no_shade() {
    let heights = ground(|_, _| 3500.0);
    let terrain = Terrain::new(heights);
    let last = SIDE - 1;
    for (row, col) in [(0, 0), (0, last), (83, 83), (last, 0), (last, last)] {
        let cell = Cell::new(row, col).unwrap();
        let view = terrain.view(cell).unwrap().unwrap();
        let expected = Shape {
            slope_deg: Some(0.0),
            aspect_deg: None,
            curvature: Some(0.0),
            above_m: [Some(0.0); 4],
        };
        assert_eq!(terrain.shape(cell).unwrap(), expected);
        for bearing in [0.0, 95.0, 359.9] {
            let level = Some(Reach {
                angle_deg: 0.0,
                is_complete: true,
            });
            assert_eq!(view.horizon(bearing), level);
            assert_eq!(view.shelter(bearing, 0), level);
        }
    }
}

/// A plane that falls towards every side in turn.
#[test]
fn slope_looks_down() {
    for bearing in [0.0_f64, 45.0, 90.0, 180.0, 200.0, 270.0] {
        let (sin, cos) = bearing.to_radians().sin_cos();
        let steep = 30.0_f64.to_radians().tan();
        let heights = ground(|east, north| 3500.0 - steep * (east * sin + north * cos));
        let terrain = Terrain::new(heights);
        let shape = terrain.shape(middle_cell()).unwrap();
        near(shape.slope_deg.unwrap(), 30.0, 0.01);
        let turn = (f64::from(shape.aspect_deg.unwrap()) - bearing + 180.0).rem_euclid(360.0);
        near(turn as f32, 180.0, 0.02);
        near(shape.curvature.unwrap(), 0.0, 1e-5);
        // Uphill the ground hides 30 degrees, downhill it is below.
        let view = terrain.view(middle_cell()).unwrap().unwrap();
        let up = view.horizon(bearing + 180.0).unwrap();
        near(up.angle_deg, 30.0, 0.2);
        let down = view.horizon(bearing).unwrap();
        near(down.angle_deg, -30.0, 0.2);
        assert!(up.is_complete && down.is_complete);
    }
}

/// A wall 600 m to the east that goes from north to south.
#[test]
fn ridge_gives_shade_from_its_side() {
    let heights = ground(|east, _| {
        if (east - 600.0).abs() < 45.0 {
            3600.0
        } else {
            3500.0
        }
    });
    let terrain = Terrain::new(heights);
    let here = middle_cell();
    let view = terrain.view(here).unwrap().unwrap();
    let east = view.horizon(90.0).unwrap();
    // The near side of the ridge is met 570 m away.
    near(east.angle_deg, (100.0_f32 / 570.0).atan().to_degrees(), 0.1);
    for bearing in [0.0, 180.0, 270.0] {
        assert_eq!(view.horizon(bearing).unwrap().angle_deg, 0.0);
    }
    // At 45 degrees the way to it is longer.
    let aside = view.horizon(40.0).unwrap().angle_deg;
    assert!(aside > 5.0 && aside < east.angle_deg - 2.0, "{aside}");
    // Within 90 and 300 m there is nothing yet.
    let shelter = |radius| view.shelter(90.0, radius).unwrap().angle_deg;
    assert_eq!([shelter(0), shelter(1)], [0.0, 0.0]);
    assert_eq!([shelter(2), shelter(3)], [east.angle_deg; 2]);
    assert_eq!(view.shelter(90.0, 4), None);

    // On the ridge itself all the ground is lower.
    let top = Cell::new(here.row(), here.col() + 20).unwrap();
    let shape = terrain.shape(top).unwrap();
    assert!(shape.above_m.iter().all(|above| above.unwrap() > 10.0));
    let foot = terrain.shape(here).unwrap();
    near(foot.above_m[1].unwrap(), 0.0, 0.0);
    assert!(foot.above_m[2].unwrap() < 0.0);
}

#[test]
fn curvature_has_the_sign_of_a_ridge() {
    // Second derivative is -0.02 along one axis.
    let heights = ground(|east, _| 3500.0 - 0.01 * east * east);
    let shape = Terrain::new(heights).shape(middle_cell()).unwrap();
    near(shape.curvature.unwrap(), 0.02, 1e-4);
}

#[test]
fn unknown_ground_is_not_flat() {
    let mut heights = ground(|_, _| 3500.0);
    let (row, col) = heights.place(middle_cell());
    let hole = row * heights.side + col + 5;
    heights.values[hole] = None;
    let terrain = Terrain::new(heights);
    let here = middle_cell();
    let view = terrain.view(here).unwrap().unwrap();
    let shape = terrain.shape(here).unwrap();
    assert_eq!(shape.slope_deg, Some(0.0));
    assert_eq!(shape.above_m, [Some(0.0), None, None, None]);
    // The hole is 150 m to the east.
    let is_complete = |bearing, radius| {
        let reach = view.shelter(bearing, radius).unwrap();
        assert_eq!(reach.angle_deg, 0.0);
        reach.is_complete
    };
    assert!(is_complete(90.0, 0));
    assert!(!is_complete(90.0, 1));
    assert!(is_complete(270.0, 3));
    assert!(!view.horizon(90.0).unwrap().is_complete);

    let beside = Cell::new(here.row(), here.col() + 4).unwrap();
    let shape = terrain.shape(beside).unwrap();
    assert_eq!((shape.slope_deg, shape.curvature), (None, None));
    let own = Cell::new(here.row(), here.col() + 5).unwrap();
    assert_eq!(terrain.view(own).unwrap(), None);
    assert_eq!(terrain.heights().at(own), None);
}

/// Without enough surroundings the horizon is not complete.
#[test]
fn short_surroundings_are_told() {
    let side = (SIDE + 20) as usize;
    let heights = Heights::new(grid(), 10, vec![Some(3500.0); side * side]).unwrap();
    let terrain = Terrain::new(heights);
    let corner = Cell::new(0, 0).unwrap();
    let view = terrain.view(corner).unwrap().unwrap();
    assert!(!view.horizon(315.0).unwrap().is_complete);
    assert!(view.shelter(315.0, 1).unwrap().is_complete);
    assert_eq!(terrain.shape(corner).unwrap().above_m[2], None);
    assert!(Heights::new(grid(), 9, vec![Some(3500.0); side * side]).is_err());
}

/// The lines of the grid lean to the west of the true north, the area is west of 75 degrees.
#[test]
fn true_north_is_not_the_line_of_the_grid() {
    let place = grid().center(middle_cell());
    let point = LonLat::try_from(place).unwrap();
    let expected = ((75.0 - point.lon).to_radians().tan() * point.lat.to_radians().sin()).atan();
    let found = north_on_grid(place).unwrap();
    assert!((found - expected.to_degrees()).abs() < 1e-3, "{found}");
    assert!((0.30..0.31).contains(&found), "{found}");
}

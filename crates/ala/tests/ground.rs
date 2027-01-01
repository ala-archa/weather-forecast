// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;

use ala::core::{Areas, ClassError, ClassMap, Ground, GroundState};
use ala::domain::{Sha256Digest, UtcInstant};
use ala::geo::{CELLS, Frame, Grid, SIDE, Zone};

/// For the team only: read here, never copied into a program or a log.
const PICTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-spec-v1.2-temperature-addendum/reference/satellite/"
);
const CELL_M2: u32 = 900;
const CUT: Frame = Frame {
    west: 460_540,
    north: 4_709_820,
    cols: 252,
    rows: 252,
};

fn grid() -> Grid {
    Grid::new(Zone::DEFAULT, 459_531, 4_710_825)
}

/// Place of the station among the covered cells.
fn station() -> usize {
    17 * 167 + 25
}

/// The cells that the pictures of the research cover, the area of the specification. Its
/// first one has the row and the column 34 here.
fn covered(cells: Vec<Areas>) -> Vec<Areas> {
    let old = 34..34 + 167;
    let cells = Grid::cells().zip(cells);
    cells
        .filter(|(cell, _)| old.contains(&cell.row()) && old.contains(&cell.col()))
        .map(|(_, areas)| areas)
        .collect()
}

/// Rows of the list by the names of their columns.
fn pictures() -> Vec<BTreeMap<String, String>> {
    let text = fs::read_to_string(format!("{PICTURES}s2.csv")).unwrap();
    let mut lines = text.lines();
    let names: Vec<_> = lines.next().unwrap().split(',').collect();
    lines
        .map(|line| {
            let values = line.split(',').map(str::to_owned);
            names.iter().map(ToString::to_string).zip(values).collect()
        })
        .collect()
}

fn map(picture: &BTreeMap<String, String>) -> ClassMap {
    let codes = fs::read(format!("{PICTURES}{}.scl8", picture["scene_id"])).unwrap();
    assert_eq!(Sha256Digest::of(&codes).to_string(), picture["crop_sha256"]);
    ClassMap::new(CUT, codes).unwrap()
}

fn picture(day: &str) -> (UtcInstant, Vec<Areas>) {
    let all = pictures();
    let one = all.iter().find(|one| one["acquired_utc"].starts_with(day));
    let one = one.unwrap();
    (
        one["acquired_utc"].parse().unwrap(),
        covered(map(one).areas(grid())),
    )
}

/// Cells around the covered ones that the margin of a picture touches.
fn rim(whole: &[Areas]) -> usize {
    let old = 34..34 + 167;
    let outside = Grid::cells()
        .zip(whole)
        .filter(|(cell, _)| !(old.contains(&cell.row()) && old.contains(&cell.col())));
    let mut count = 0;
    for (cell, areas) in outside {
        let is_beside = (33..202).contains(&cell.row()) && (33..202).contains(&cell.col());
        assert!(is_beside || areas.uncovered == CELL_M2);
        assert!(areas.uncovered > 0 && areas.total() == CELL_M2);
        count += usize::from(areas.land() > 0);
    }
    count
}

/// Exact areas of S03, the picture with clouds everywhere is one of the six.
#[test]
fn six_pictures_have_the_areas_of_the_specification() {
    let pictures = pictures();
    assert_eq!(pictures.len(), 6);
    let mut without_land = 0;
    for picture in &pictures {
        let name = &picture["scene_id"];
        let number = |column: &str| picture[column].parse::<u32>().unwrap();
        let whole = map(picture).areas(grid());
        assert_eq!(whole.len(), CELLS);
        let cells = covered(whole.clone());
        assert_eq!(cells.len(), 27_889);
        // Nothing is known around them, and it is not taken for bare ground.
        let seen = |cells: &[Areas]| cells.iter().filter(|one| one.land() > 0).count();
        assert_eq!(seen(&whole) - seen(&cells), rim(&whole), "{name}");
        assert!(cells.iter().all(|one| one.total() == CELL_M2), "{name}");
        let all: Areas = cells.iter().sum();
        for (class, area) in all.classes.iter().enumerate() {
            assert_eq!(*area, number(&format!("scl{class}_m2")), "{name} {class}");
        }
        assert_eq!((all.uncovered, all.total()), (0, 25_100_100), "{name}");
        assert_eq!(all.land(), number("land_observed_m2"), "{name}");
        let count = |test: fn(&Areas) -> bool| cells.iter().filter(|one| test(one)).count();
        let hidden = count(|one| one.land() == 0);
        assert_eq!(hidden, number("cells_no_land") as usize, "{name}");
        let full = count(|one| one.land() == CELL_M2);
        assert_eq!(full, number("cells_fully_observed") as usize, "{name}");
        let station = cells[station()];
        assert_eq!(station.land(), number("station_land_m2"), "{name}");
        assert_eq!(station.snow_or_ice(), number("station_scl11_m2"), "{name}");
        // No land means no answer, neither for a cell nor for the whole area.
        let is_known = |one: &Areas| one.snow_ice_fraction().is_some() == (one.land() > 0);
        assert!(cells.iter().all(is_known) && is_known(&all), "{name}");
        if all.land() == 0 {
            without_land += 1;
            let is_unknown = |one: &Areas| one.state() == GroundState::Unknown;
            assert!(cells.iter().all(is_unknown), "{name}");
        }
    }
    assert_eq!(without_land, 1);
}

#[test]
fn share_of_snow_belongs_to_the_land_that_is_seen() {
    let (_, cells) = picture("2026-12-30");
    let all: Areas = cells.iter().sum();
    assert!((all.coverage() - 0.4367).abs() < 5e-5);
    assert!((all.snow_ice_fraction().unwrap() - 0.8125).abs() < 5e-5);
}

#[test]
fn clouds_keep_the_older_sight_with_its_time() {
    let (clear_at, clear) = picture("2026-12-27");
    let (cloudy_at, cloudy) = picture("2026-12-28");
    let mut ground = Ground::default();
    assert!(ground.current().is_none());
    ground.add(clear_at, clear.clone());
    let before = ground.usable().to_vec();
    ground.add(cloudy_at, cloudy.clone());
    assert_eq!(ground.usable(), before);
    let current = ground.current().unwrap();
    assert_eq!((current.at, &current.areas), (cloudy_at, &cloudy));
    assert_eq!(current.areas[station()].snow_ice_fraction(), None);

    let seen = ground.usable()[station()].as_ref().unwrap();
    assert_eq!((seen.at, seen.areas), (clear_at, clear[station()]));
    let day_later = clear_at.shifted(24 * 3600).unwrap();
    assert!((seen.age_h(day_later) - 24.0).abs() < 1e-9);
    // A cell that was hidden both times stays without an answer.
    let hidden = clear.iter().position(|one| one.land() == 0).unwrap();
    assert_eq!(ground.usable()[hidden], None);
}

#[test]
fn later_picture_wins_in_any_order_and_only_where_it_shows_land() {
    let old = picture("2026-12-23");
    let new = picture("2026-12-30");
    let (mut one, mut other) = (Ground::default(), Ground::default());
    for (at, cells) in [&old, &new] {
        one.add(*at, cells.clone());
    }
    for (at, cells) in [&new, &old] {
        other.add(*at, cells.clone());
    }
    assert_eq!(one, other);
    assert_eq!(one.current().unwrap().at, new.0);
    let (covered, around) = one.usable().split_at(old.1.len());
    assert!(around.iter().all(Option::is_none));
    for (index, seen) in covered.iter().enumerate() {
        let expected = [&new, &old].into_iter().find(|one| one.1[index].land() > 0);
        let expected = expected.map(|(at, cells)| (*at, cells[index]));
        assert_eq!(seen.as_ref().map(|seen| (seen.at, seen.areas)), expected);
    }
}

#[test]
fn of_two_pictures_of_one_moment_the_fuller_one_counts() {
    let at = "2026-12-30T05:57:15Z".parse().unwrap();
    let map = |cols| {
        let frame = Frame { cols, ..CUT };
        let codes = vec![11; frame.len()];
        covered(ClassMap::new(frame, codes).unwrap().areas(grid()))
    };
    // The narrow one ends inside of the first column.
    let (narrow, wide) = (map(1), map(2));
    assert_eq!((narrow[0].land(), wide[0].land()), (9 * 30, 29 * 30));
    for order in [[&narrow, &wide], [&wide, &narrow]] {
        let mut ground = Ground::default();
        for cells in order {
            ground.add(at, cells.clone());
        }
        assert_eq!(ground.usable()[0].as_ref().unwrap().areas, wide[0]);
    }
}

#[test]
fn area_outside_of_the_picture_is_told_apart() {
    // Two pixels: 9 m of the first one and all of the second one are in the first cell.
    let frame = Frame {
        west: 460_540,
        north: 4_709_805,
        cols: 2,
        rows: 1,
    };
    let map = ClassMap::new(frame, vec![11, 5]).unwrap();
    let cells = covered(map.areas(grid()));
    let first = cells[0];
    assert_eq!((first.classes[11], first.classes[5]), (9 * 20, 20 * 20));
    assert_eq!(first.uncovered, 900 - 580);
    assert!((first.coverage() - 580.0 / 900.0).abs() < 1e-12);
    assert_eq!(first.snow_ice_fraction(), Some(180.0 / 580.0));
    let all: Areas = cells.iter().sum();
    assert_eq!((all.land(), all.total()), (580, 25_100_100));

    let nothing = ClassMap::new(Frame::default(), Vec::new()).unwrap();
    let cells = nothing.areas(grid());
    assert!(cells.iter().all(|one| one.uncovered == CELL_M2));
    assert!(cells.iter().all(|one| one.state() == GroundState::Unknown));
}

#[test]
fn most_of_a_cell_gives_its_state() {
    let state = |parts: &[(usize, u32)]| {
        let mut areas = Areas::default();
        for (class, area) in parts {
            areas.classes[*class] = *area;
        }
        areas.uncovered = CELL_M2 - parts.iter().map(|part| part.1).sum::<u32>();
        areas.state()
    };
    use GroundState::{Bare, SnowOrIce, Unknown, Water};
    assert_eq!(state(&[(11, 900)]), SnowOrIce);
    assert_eq!(state(&[(4, 300), (5, 300), (11, 300)]), Bare);
    assert_eq!(state(&[(6, 900)]), Water);
    // None of these is land without snow.
    for class in [0, 1, 2, 3, 7, 8, 9, 10] {
        assert_eq!(state(&[(class, 900)]), Unknown, "{class}");
        assert_eq!(state(&[(class, 450), (5, 450)]), Unknown, "{class}");
        assert_eq!(state(&[(class, 440), (5, 460)]), Bare, "{class}");
    }
    assert_eq!(state(&[(5, 450)]), Unknown);
    assert_eq!(state(&[(5, 450), (11, 450)]), SnowOrIce);
    let water = Areas {
        classes: [0, 0, 0, 0, 0, 0, 900, 0, 0, 0, 0, 0],
        uncovered: 0,
    };
    assert_eq!((water.land(), water.snow_ice_fraction()), (0, None));
}

#[test]
fn damaged_maps_are_refused() {
    let wrong = |codes: Vec<u8>| ClassMap::new(CUT, codes).unwrap_err();
    assert_eq!(wrong(vec![4; 100]), ClassError::Size(100));
    let mut codes = vec![4; CUT.len()];
    codes[77] = 12;
    assert_eq!(wrong(codes), ClassError::Class(12));
}

#[test]
fn cut_takes_the_pixels_that_touch_the_grid() {
    let tile = Frame {
        west: 399_960,
        north: 4_800_000,
        cols: 5490,
        rows: 5490,
    };
    let whole = Frame {
        west: 459_520,
        north: 4_710_840,
        cols: 354,
        rows: 354,
    };
    assert_eq!(tile.cut(grid()), (2978, 4458, whole));
    // The tile ends inside of the grid.
    let part = Frame { cols: 3100, ..tile };
    let (col, row, cut) = part.cut(grid());
    assert_eq!((col, row, cut.cols, cut.rows), (2978, 4458, 122, 354));
    // It begins inside.
    let west = 459_531 + SIDE * 30 - 40;
    let (col, _, cut) = Frame { west, ..tile }.cut(grid());
    assert_eq!((col, cut.west, cut.cols), (0, west, 2));
    let elsewhere = Frame {
        west: 600_000,
        ..tile
    };
    assert!(elsewhere.cut(grid()).2.is_empty());
    let elsewhere = Frame {
        north: 4_700_000,
        ..tile
    };
    assert!(elsewhere.cut(grid()).2.is_empty());
}

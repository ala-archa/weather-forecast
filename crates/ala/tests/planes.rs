// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ala::geo::{Cell, Grid, SIDE};
use ala::wire::{
    Allowed, Hour, HourField, MISSING, PlaneError, PlaneField, Planes, Static, StaticField,
    TimeOfValue,
};
use lab::samples;
use lab::synthetic::{REFERENCE_SIDE, SHIFT};
use serde::Deserialize;

macro_rules! spec_file {
    ($path:literal) => {
        include_bytes!(concat!("../../../doc/ala-archa-rust-spec-v1.0/", $path))
    };
}

fn cell(row: u32, col: u32) -> Cell {
    Cell::new(row, col).unwrap()
}

fn unpack(bytes: &[u8]) -> Vec<u8> {
    zstd::decode_all(bytes).unwrap()
}

/// The cells that the grid of the specification has as well, field by field.
fn shared<F: PlaneField>(planes: &Planes<F>) -> Vec<u8> {
    let (side, old) = (SIDE as usize, REFERENCE_SIDE as usize);
    let rows = SHIFT as usize..SHIFT as usize + old;
    let mut found = Vec::new();
    for &field in F::ALL {
        for row in rows.clone() {
            let start = row * side + SHIFT as usize;
            found.extend(&planes.plane(field)[2 * start..2 * (start + old)]);
        }
    }
    found
}

/// Heights and ice of the new files are those of the specification in every shared cell.
#[test]
fn static_example_is_reproduced() {
    let planes = samples::ground().unwrap().planes().unwrap();
    assert_eq!(planes.as_bytes().len(), 220_900);
    let expected = unpack(spec_file!("fixtures/static.zst"));
    assert_eq!(expected.len(), 111_556);
    assert!(shared(&planes) == expected);
    let height = planes.get(StaticField::Height, cell(51, 59));
    assert_eq!(height, Some(3369.0));
}

#[test]
fn hourly_examples_are_reproduced() {
    let ground = samples::ground().unwrap();
    let examples: [(u32, &[u8]); 2] = [
        (0, spec_file!("fixtures/h000.zst")),
        (1, spec_file!("fixtures/h001.zst")),
    ];
    for (hour, packed) in examples {
        let planes = ground.hour(hour).unwrap();
        assert_eq!(planes.as_bytes().len(), 1_988_100);
        let (expected, found) = (unpack(packed), shared(&planes));
        assert_eq!(expected.len(), 1_004_004);
        for &field in HourField::ALL {
            let start = field.index() * 55_778;
            let place = start..start + 55_778;
            let same = found[place.clone()] == expected[place];
            assert!(same, "{field:?} at hour {hour}");
        }
        assert!(found == expected);
    }
}

#[test]
fn decoded_values_give_the_same_bytes_again() {
    fn check<F: PlaneField>(name: &str) {
        let file = samples::release().unwrap().join(name);
        let bytes = unpack(&std::fs::read(file).unwrap());
        let planes = Planes::<F>::decode(bytes.clone()).unwrap();
        let mut copy = Planes::<F>::missing();
        for &field in F::ALL {
            for cell in Grid::cells() {
                copy.set(field, cell, planes.get(field, cell)).unwrap();
            }
        }
        assert!(copy.as_bytes() == bytes);
    }
    check::<StaticField>("static.zst");
    check::<HourField>("h000.zst");
}

/// Stored number after writing one value.
fn stored(field: HourField, value: f64) -> Option<i16> {
    let mut planes = Hour::missing();
    let at = cell(3, 5);
    // A refused value must also remove the previous one.
    planes.set(field, at, Some(0.0)).unwrap();
    let result = planes.set(field, at, Some(value));
    let bytes = planes.plane(field);
    let offset = at.index() * 2;
    let number = i16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
    assert_eq!(result.is_err(), number == MISSING, "{field:?} {value}");
    if let Err(error) = result {
        assert_eq!((error.field, error.cell), (field.spec().id, at));
        assert_eq!(planes.get(field, at), None);
    }
    result.is_ok().then_some(number)
}

#[test]
fn halves_are_rounded_away_from_zero() {
    for (value, expected) in [
        (0.05, 1),
        (-0.05, -1),
        (0.04, 0),
        (-0.04, 0),
        (0.25, 3),
        (-0.25, -3),
        (-12.7, -127),
        (-0.1, -1),
    ] {
        for field in [HourField::T2, HourField::U10, HourField::V10] {
            assert_eq!(stored(field, value), Some(expected), "{value}");
        }
    }
    let mut planes = Hour::missing();
    planes.set(HourField::T2, cell(0, 0), Some(-0.1)).unwrap();
    planes.set(HourField::T2, cell(0, 1), Some(-12.7)).unwrap();
    planes.set(HourField::T2, cell(0, 2), Some(25.8)).unwrap();
    assert_eq!(planes.as_bytes()[..6], [0xff, 0xff, 0x81, 0xff, 0x02, 0x01]);
    assert_eq!(planes.get(HourField::T2, cell(0, 1)), Some(-12.7));
}

#[test]
fn a_missing_value_is_not_a_number() {
    let mut planes = Hour::missing();
    assert!(planes.as_bytes().chunks(2).all(|pair| pair == [0x00, 0x80]));
    let at = cell(10, 20);
    planes.set(HourField::Freezing, at, Some(0.0)).unwrap();
    assert_eq!(planes.get(HourField::Freezing, at), Some(0.0));
    planes.set(HourField::Freezing, at, None).unwrap();
    assert_eq!(planes.get(HourField::Freezing, at), None);

    for (value, expected) in [
        (-32767.0, Some(-32767)),
        (32767.0, Some(32767)),
        (32767.4, Some(32767)),
        (-32768.0, None),
        (-32767.5, None),
        (32768.0, None),
        (32767.5, None),
        (1e300, None),
        (f64::NAN, None),
        (f64::INFINITY, None),
        (f64::NEG_INFINITY, None),
    ] {
        assert_eq!(stored(HourField::Freezing, value), expected, "{value}");
    }
    assert_eq!(stored(HourField::T2, 3276.8), None);
}

#[test]
fn every_value_has_its_own_place() {
    // Row, column and the byte in the plane, calculated by hand.
    for (row, col, place) in [
        (0, 0, 0),
        (0, 234, 468),
        (234, 0, 109_980),
        (234, 234, 110_448),
        (51, 59, 24_088),
    ] {
        for (number, &field) in HourField::ALL.iter().enumerate() {
            let mut planes = Hour::missing();
            planes.set(field, cell(row, col), Some(1.0)).unwrap();
            let changed: Vec<_> = planes
                .as_bytes()
                .chunks(2)
                .enumerate()
                .filter(|(_, pair)| *pair != [0x00, 0x80])
                .map(|(index, _)| index * 2)
                .collect();
            assert_eq!(changed, [number * 110_450 + place], "{field:?} {row} {col}");
        }
    }
}

#[test]
fn bounds_hold_for_writing_and_reading() {
    for &field in HourField::ALL {
        let (min, max) = match field {
            HourField::Rh2 | HourField::Cloud | HourField::PWet | HourField::PGust => (0, 100),
            HourField::Gust | HourField::Precip | HourField::Ps => (0, i16::MAX),
            HourField::Phase => (0, 4),
            HourField::SnowState => (0, 5),
            HourField::Flags => (0, 1023),
            _ => (-i16::MAX, i16::MAX),
        };
        for number in [
            i32::from(min) - 1,
            i32::from(min),
            i32::from(max),
            i32::from(max) + 1,
        ] {
            let allowed = (i32::from(min)..=i32::from(max)).contains(&number);
            let value = f64::from(number) / f64::from(field.spec().scale);
            assert_eq!(
                stored(field, value).is_some(),
                allowed,
                "{field:?} {number}"
            );

            let Ok(number) = i16::try_from(number) else {
                continue;
            };
            if number == MISSING {
                continue;
            }
            let mut bytes = Hour::missing().as_bytes().to_vec();
            let index = cell(51, 59).index();
            let at = field.index() * 110_450 + index * 2;
            bytes[at..at + 2].copy_from_slice(&number.to_le_bytes());
            let refused = PlaneError::Forbidden {
                field: field.spec().id,
                index,
                stored: number,
            };
            assert_eq!(Hour::decode(bytes).err(), (!allowed).then_some(refused));
        }
    }
    // A code between two others is not one of them.
    for field in [HourField::Phase, HourField::SnowState, HourField::Flags] {
        assert_eq!(stored(field, 1.4), None);
        assert_eq!(stored(field, f64::NAN), None);
    }
    let mut planes = Static::missing();
    for (value, ok) in [(0.0, true), (100.0, true), (101.0, false), (255.0, false)] {
        let result = planes.set(StaticField::Ice, cell(0, 0), Some(value));
        assert_eq!(result.is_ok(), ok, "{value}");
    }
}

#[test]
fn other_lengths_are_refused() {
    let hour = Hour::missing().as_bytes().to_vec();
    for actual in [0, 1, 220_900, 1_004_004, 1_988_099, 1_988_101] {
        let mut bytes = hour.clone();
        bytes.resize(actual, 0);
        let expected = 1_988_100;
        let error = PlaneError::Length { expected, actual };
        assert_eq!(Hour::decode(bytes), Err(error));
    }
    assert!(Static::decode(hour).is_err());
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Contract {
    version: u32,
    missing: i16,
    order: String,
    dtype: String,
    fields: Vec<ContractField>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractField {
    index: usize,
    id: String,
    unit: String,
    multiply_for_storage: u16,
    time: String,
    #[serde(rename = "name")]
    _name: String,
}

#[test]
fn fields_match_the_contract() {
    let text = include_str!("../../../contracts/fields.yaml");
    let contract: Contract = serde_saphyr::from_str(text).unwrap();
    assert_eq!((contract.version, contract.missing), (1, MISSING));
    assert_eq!(contract.order, "field,row,col");
    assert_eq!(contract.dtype, "int16-le");
    assert_eq!(contract.fields.len(), HourField::ALL.len());
    for (number, (expected, &field)) in contract.fields.iter().zip(HourField::ALL).enumerate() {
        let spec = field.spec();
        assert_eq!((expected.index, field.index()), (number, number));
        assert_eq!((spec.id, spec.unit), (&*expected.id, &*expected.unit));
        assert_eq!(spec.scale, expected.multiply_for_storage, "{}", spec.id);
        let time = match field.time() {
            TimeOfValue::Start => "start",
            TimeOfValue::Interval => "interval",
        };
        assert_eq!(time, expected.time, "{}", spec.id);
        let is_code = !matches!(spec.allowed, Allowed::Range(..));
        assert_eq!(is_code, ["code", "bits"].contains(&spec.unit));
    }
}

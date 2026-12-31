use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::{FieldSpec, Hour, HourField, MISSING, PlaneField, Static, StaticField};
use crate::domain::{Seq, UtcHour, UtcSecond, WindVector};
use crate::geo::Cell;

/// Forecast of one cell in physical units, a missing value stays missing.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    seq: Seq,
    cell: Cell,
    height: Option<Value>,
    ice: Option<Value>,
    series: Vec<PointHour>,
}

/// Values of one hour.
#[derive(Debug, Clone, PartialEq)]
struct PointHour {
    start: UtcSecond,
    /// In the order of [`HourField::ALL`].
    values: Vec<Option<Value>>,
    /// In m/s, rounded to 0.01.
    wind_speed: Option<f64>,
    /// Whole degrees clockwise from north, absent in calm.
    wind_from_deg: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
enum Value {
    /// Codes and everything that is stored without a fraction.
    Whole(i16),
    Decimal(f64),
}

/// All fields of one cell in one hour, as they are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellHour([Option<i16>; HourField::ALL.len()]);

impl CellHour {
    /// Takes stored numbers from outside, absent when one of them is not allowed.
    pub fn decode(mut stored: impl FnMut(HourField) -> Option<i16>) -> Option<Self> {
        let mut values = [None; HourField::ALL.len()];
        for (value, &field) in values.iter_mut().zip(HourField::ALL) {
            let number = stored(field)?;
            if number != MISSING {
                *value = Some(number).filter(|&number| field.spec().allowed.contains(number));
                (*value)?;
            }
        }
        Some(Self(values))
    }

    fn get(&self, field: HourField) -> Option<f64> {
        self.0[field.index()].map(|stored| field.spec().physical(stored))
    }
}

impl Hour {
    pub fn cell(&self, cell: Cell) -> CellHour {
        let mut values = [None; HourField::ALL.len()];
        for (value, &field) in values.iter_mut().zip(HourField::ALL) {
            *value = self.stored(field, cell);
        }
        CellHour(values)
    }
}

impl Point {
    pub fn new(seq: Seq, cell: Cell, terrain: &Static) -> Self {
        Self {
            seq,
            cell,
            height: value(
                StaticField::Height.spec(),
                terrain.stored(StaticField::Height, cell),
            ),
            ice: value(
                StaticField::Ice.spec(),
                terrain.stored(StaticField::Ice, cell),
            ),
            series: Vec::new(),
        }
    }

    /// Adds the next hour of the series.
    pub fn push(&mut self, start: UtcHour, hour: &CellHour) {
        let wind = hour
            .get(HourField::U10)
            .zip(hour.get(HourField::V10))
            .and_then(|(u, v)| WindVector::new(u, v).ok());
        self.series.push(PointHour {
            start: start.start(),
            values: HourField::ALL
                .iter()
                .zip(hour.0)
                .map(|(field, stored)| value(field.spec(), stored))
                .collect(),
            wind_speed: wind.map(|wind| (wind.speed().ms() * 100.0).round() / 100.0),
            // Calm is judged by the exact speed, only then the angle is rounded.
            wind_from_deg: wind
                .and_then(WindVector::direction)
                .map(|from| from.degrees().round() as u16 % 360),
        });
    }
}

fn value(spec: FieldSpec, stored: Option<i16>) -> Option<Value> {
    stored.map(|stored| match spec.scale {
        1 => Value::Whole(stored),
        _ => Value::Decimal(spec.physical(stored)),
    })
}

impl Serialize for Point {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("seq", &self.seq)?;
        map.serialize_entry("col", &self.cell.col())?;
        map.serialize_entry("row", &self.cell.row())?;
        map.serialize_entry("z_m", &self.height)?;
        map.serialize_entry("ice_percent", &self.ice)?;
        map.serialize_entry("series", &self.series)?;
        map.end()
    }
}

impl Serialize for PointHour {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("start", &self.start)?;
        for (field, value) in HourField::ALL.iter().zip(&self.values) {
            map.serialize_entry(field.spec().id, value)?;
        }
        map.serialize_entry("wind_speed", &self.wind_speed)?;
        map.serialize_entry("wind_from_deg", &self.wind_from_deg)?;
        map.end()
    }
}

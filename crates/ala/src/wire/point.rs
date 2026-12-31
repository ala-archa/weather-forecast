use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::{Hour, HourField, PlaneField, Planes, Static, StaticField};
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

impl Point {
    pub fn new(seq: Seq, cell: Cell, terrain: &Static) -> Self {
        Self {
            seq,
            cell,
            height: value(terrain, StaticField::Height, cell),
            ice: value(terrain, StaticField::Ice, cell),
            series: Vec::new(),
        }
    }

    /// Adds the next hour of the series.
    pub fn push(&mut self, start: UtcHour, hour: &Hour) {
        let get = |field| hour.get(field, self.cell);
        let wind = get(HourField::U10)
            .zip(get(HourField::V10))
            .and_then(|(u, v)| WindVector::new(u, v).ok());
        self.series.push(PointHour {
            start: start.start(),
            values: HourField::ALL
                .iter()
                .map(|&field| value(hour, field, self.cell))
                .collect(),
            wind_speed: wind.map(|wind| (wind.speed().ms() * 100.0).round() / 100.0),
            // Calm is judged by the exact speed, only then the angle is rounded.
            wind_from_deg: wind
                .and_then(WindVector::direction)
                .map(|from| from.degrees().round() as u16 % 360),
        });
    }
}

fn value<F: PlaneField>(planes: &Planes<F>, field: F, cell: Cell) -> Option<Value> {
    if field.spec().scale == 1 {
        planes.stored(field, cell).map(Value::Whole)
    } else {
        planes.get(field, cell).map(Value::Decimal)
    }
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

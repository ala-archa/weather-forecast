//! Profiles of free air out of the catalog of the model fields.

use thiserror::Error;

use super::{DecodeError, Excerpt};
use std::collections::BTreeSet;

use crate::core::{
    self, Profile, ProfileError, Restorations, Surface, Unusable, WITHHELD, restore,
};
use crate::domain::{
    Geometry, Level, Pressure, PressureUnit, SourceUnit, SurfaceNode, Timing, UtcSecond, WindVector,
};
use crate::store::{Available, SnapshotStore, StoreError};

pub(super) const ZERO_CELSIUS_K: f64 = 273.15;

/// Names that a source gives to the fields of its columns.
#[derive(Debug)]
pub struct ColumnFields {
    pub source: &'static str,
    /// From the bottom up.
    pub levels_hpa: &'static [u16],
    /// In metres, not the geopotential.
    pub height: &'static str,
    pub temperature: &'static str,
    /// Towards the east and towards the north.
    pub wind: [&'static str; 2],
    pub surface_pressure: &'static str,
}

pub const GFS_COLUMN: ColumnFields = ColumnFields {
    source: "gfs025",
    levels_hpa: &[750, 700, 650, 600, 550, 500, 450, 400],
    height: "HGT",
    temperature: "TMP",
    wind: ["UGRD", "VGRD"],
    surface_pressure: "PRES",
};

pub const IFS_COLUMN: ColumnFields = ColumnFields {
    source: "ifs025",
    levels_hpa: &[700, 600, 500, 400],
    height: "gh",
    temperature: "t",
    wind: ["u", "v"],
    surface_pressure: "sp",
};

pub const AIFS_COLUMN: ColumnFields = ColumnFields {
    source: "aifs025",
    ..IFS_COLUMN
};

#[derive(Debug, Error)]
pub enum ReadProfileError {
    #[error("the geometry has no node {0}")]
    UnknownNode(u32),
    #[error("{variable} is in {unit}")]
    Unit {
        variable: &'static str,
        unit: SourceUnit,
    },
    #[error(transparent)]
    Profile(#[from] ProfileError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Decode(#[from] DecodeError),
}

/// Fields of one run at one moment above one node.
struct Reader<'a> {
    known: Vec<&'a Available>,
    /// Of the value in the excerpts.
    position: usize,
    store: &'a SnapshotStore,
}

impl<'a> Reader<'a> {
    /// Returns the height of the ground of the model too. Fields of another geometry are
    /// left out.
    fn new(
        fields: &ColumnFields,
        known: &'a [Available],
        (run, time): (UtcSecond, UtcSecond),
        (geometry, node): (&Geometry, u32),
        store: &'a SnapshotStore,
    ) -> Result<(Self, f64), ReadProfileError> {
        let is_node = |one: &SurfaceNode| one.index == node;
        let position = geometry.nodes().iter().position(is_node);
        let position = position.ok_or(ReadProfileError::UnknownNode(node))?;
        let ground = geometry.nodes().get(position);
        // Moved values do not belong to the ground of the model any more.
        let ground = ground
            .and_then(|node| node.surface_m)
            .filter(|_| geometry.allows_correction())
            .ok_or(ProfileError::NoSurfaceHeight)?;
        let id = geometry.id();
        let known = known.iter().filter(|one| {
            let (record, key) = (&one.record, &one.record.key);
            key.source.to_string() == fields.source
                && (key.run, key.member, key.timing) == (run, None, Timing::Instant(time))
                && record.geometry == id
        });
        let reader = Self {
            known: known.collect(),
            position,
            store,
        };
        Ok((reader, ground))
    }

    fn bottom(
        &self,
        fields: &ColumnFields,
    ) -> Result<Result<Pressure, Unusable>, ReadProfileError> {
        let value = self.value(fields.surface_pressure, Level::Surface, SourceUnit::Pascal)?;
        Ok(value
            .and_then(|pa| Pressure::new(pa, PressureUnit::Pa).map_err(|_| Unusable::NotFinite)))
    }

    fn value(
        &self,
        variable: &'static str,
        level: Level,
        unit: SourceUnit,
    ) -> Result<Result<f64, Unusable>, ReadProfileError> {
        let absent = Err(Unusable::Absent(variable.to_owned()));
        let mut fields = self.known.iter().map(|one| &one.record);
        let field = fields.find(|one| one.key.variable == variable && one.key.level == level);
        let Some(field) = field else {
            return Ok(absent);
        };
        if let Some(reason) = &field.rejection {
            return Ok(Err(Unusable::Rejected {
                variable: variable.to_owned(),
                reason: reason.clone(),
            }));
        }
        if field.unit != unit {
            let unit = field.unit;
            return Err(ReadProfileError::Unit { variable, unit });
        }
        let excerpt = Excerpt::decode(&self.store.object(field.sha256)?)?;
        let value = excerpt.values().get(self.position).copied().flatten();
        Ok(value.map(f64::from).map_or(absent, Ok))
    }
}

/// Reads the profile of one run at a moment that the run has itself, nothing is
/// interpolated in time.
///
/// `known` holds the last revisions of the fields: a rejected one is a reason to leave
/// its level out and not to look for an earlier one. Fields of another geometry are not
/// taken, their values belong to another ground.
pub fn read_profile(
    fields: &ColumnFields,
    known: &[Available],
    (run, time): (UtcSecond, UtcSecond),
    (geometry, node): (&Geometry, u32),
    store: &SnapshotStore,
) -> Result<Profile, ReadProfileError> {
    let (reader, ground) = Reader::new(fields, known, (run, time), (geometry, node), store)?;
    let bottom = reader
        .bottom(fields)?
        .map_err(ProfileError::NoSurfacePressure)?;
    let mut levels = Vec::with_capacity(fields.levels_hpa.len());
    for &hpa in fields.levels_hpa {
        let level = Level::PressureHpa(hpa);
        let height = reader.value(fields.height, level, SourceUnit::Metre)?;
        let temperature = reader.value(fields.temperature, level, SourceUnit::Kelvin)?;
        let values = height.and_then(|height| Ok((height, temperature? - ZERO_CELSIUS_K)));
        // Levels are positive numbers of the code.
        if let Ok(pressure) = Pressure::new(hpa.into(), PressureUnit::HPa) {
            levels.push((pressure, values));
        }
    }
    Ok(Profile::new(ground, bottom, levels)?)
}

/// Hides every level of `WITHHELD` at every moment of the known runs and counts the errors
/// of its restoring at one node. A run or a moment without a usable profile is counted
/// among the absent ones.
pub fn restore_levels(
    fields: &ColumnFields,
    known: &[Available],
    (geometry, node): (&Geometry, u32),
    store: &SnapshotStore,
) -> Result<[Restorations; WITHHELD.len()], ReadProfileError> {
    let moments: BTreeSet<(UtcSecond, UtcSecond)> = known
        .iter()
        .map(|one| &one.record.key)
        .filter(|key| {
            key.source.to_string() == fields.source && matches!(key.level, Level::PressureHpa(_))
        })
        .filter_map(|key| match key.timing {
            Timing::Instant(time) => Some((key.run, time)),
            Timing::Over(..) => None,
        })
        .collect();
    let mut found: [Restorations; WITHHELD.len()] = Default::default();
    for moment in moments {
        let (surface, levels) = read_levels(fields, known, moment, (geometry, node), store)?;
        for (restorations, hidden) in found.iter_mut().zip(WITHHELD) {
            restorations.add(restore(&surface, &levels, hidden));
        }
    }
    Ok(found)
}

/// Levels of one moment with whatever they have, those without a height are left out.
/// Of the surface only the height and the pressure are read.
fn read_levels(
    fields: &ColumnFields,
    known: &[Available],
    moment: (UtcSecond, UtcSecond),
    place: (&Geometry, u32),
    store: &SnapshotStore,
) -> Result<(Surface, Vec<core::Level>), ReadProfileError> {
    let (reader, height) = Reader::new(fields, known, moment, place, store)?;
    let surface = Surface {
        height,
        pressure: reader.bottom(fields)?.ok(),
        temperature: None,
        humidity: None,
        wind: None,
    };
    let mut levels = Vec::with_capacity(fields.levels_hpa.len());
    for &hpa in fields.levels_hpa {
        let level = Level::PressureHpa(hpa);
        let speed = |variable| reader.value(variable, level, SourceUnit::MetrePerSecond);
        let height = reader.value(fields.height, level, SourceUnit::Metre)?;
        let temperature = reader.value(fields.temperature, level, SourceUnit::Kelvin)?;
        let [u, v] = fields.wind.map(speed);
        let wind = u?.ok().zip(v?.ok());
        if let (Ok(height), Ok(pressure)) = (height, Pressure::new(hpa.into(), PressureUnit::HPa)) {
            levels.push(core::Level {
                height,
                pressure,
                temperature: temperature.ok().map(|kelvin| kelvin - ZERO_CELSIUS_K),
                humidity: None,
                wind: wind.and_then(|(u, v)| WindVector::new(u, v).ok()),
            });
        }
    }
    Ok((surface, levels))
}

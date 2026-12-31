//! Writes the values for the outings down, so that they outlive the fields themselves.
//!
//! They lie among the forecasts of single places: a set is written once, with its own
//! time and with the snapshot of its cutoff, just like a forecast that is made of it.
//! Such an entry has no hours.

use serde::{Deserialize, Serialize};

use super::{
    Absence, EnsembleId, Found, IFS_GRID, OutingError, OutingInputs, OutingQuantity, Row, Support,
    field_key,
};
use crate::domain::{
    PhysicalKey, Sha256Digest, SourceId, SurfaceNode, Timing, UtcHour, UtcInstant, UtcSecond,
};
use crate::store::{Admission, ForecastKey, ForecastLog};

const VARIANT: &str = "window-w1-inputs";

#[derive(Serialize, Deserialize)]
enum Format {
    #[serde(rename = "ala-outings-1")]
    V1,
}

/// What the keys of all rows have in common is there once.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    format: Format,
    cutoff: UtcHour,
    run: UtcSecond,
    geometry: Sha256Digest,
    place: Sha256Digest,
    surface: SurfaceNode,
    supports: Vec<Support>,
    members: Vec<MemberRows>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberRows {
    member: u8,
    source: SourceId,
    rows: Vec<ShortRow>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortRow {
    quantity: OutingQuantity,
    timing: Timing,
    found: Result<Found, Absence>,
}

/// A set that has been written down.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    /// Of the contents. A forecast names its set by it.
    pub id: Sha256Digest,
    pub snapshot: Sha256Digest,
    pub frozen_at: UtcInstant,
    pub inputs: OutingInputs,
}

impl OutingInputs {
    /// Keeps the set together with its gaps. The first one stays, another set of the same
    /// cutoff and node is a conflict.
    pub fn keep(
        &self,
        log: &mut ForecastLog,
        snapshot: Sha256Digest,
        now: impl FnOnce() -> Option<UtcInstant>,
    ) -> Result<Admission, OutingError> {
        let contents = self.encode()?;
        let key = key(self.cutoff, self.id.geometry, self.id.node);
        Ok(log.freeze(&key, snapshot, (&contents, &[]), now)?)
    }

    /// The set as it was kept. The fields of the model are not needed any more.
    pub fn kept(
        log: &ForecastLog,
        cutoff: UtcHour,
        (geometry, node): (Sha256Digest, u32),
    ) -> Result<Option<Kept>, OutingError> {
        let Some(entry) = log.read(&key(cutoff, geometry, node))? else {
            return Ok(None);
        };
        let inputs = Self::decode(&entry.details)?;
        if (inputs.cutoff, inputs.id.geometry, inputs.id.node) != (cutoff, geometry, node) {
            return Err(OutingError::Kept("they are of another place".to_owned()));
        }
        Ok(Some(Kept {
            id: Sha256Digest::of(entry.details.as_bytes()),
            snapshot: entry.snapshot,
            frozen_at: entry.frozen_at,
            inputs,
        }))
    }

    /// The set of an evening at whatever node it was, the only one of the experiment.
    pub fn of_evening(log: &ForecastLog, cutoff: UtcHour) -> Result<Option<Kept>, OutingError> {
        let places = log.places(cutoff, VARIANT)?;
        let place = match places.as_slice() {
            [] => return Ok(None),
            [one] => one,
            _ => return Err(OutingError::Kept("they are of several places".to_owned())),
        };
        let node = place.site.strip_prefix(IFS_GRID);
        let node = node.and_then(|rest| rest.strip_prefix('-')?.parse().ok());
        let node = node.ok_or_else(|| OutingError::Kept("the node has no number".to_owned()))?;
        Self::kept(log, cutoff, (place.site_version, node))
    }

    fn encode(&self) -> Result<String, OutingError> {
        let damaged = |reason: &str| OutingError::Kept(reason.to_owned());
        let first = self.rows.first().ok_or_else(|| damaged("no rows"))?;
        let mut members: Vec<MemberRows> = Vec::new();
        for row in &self.rows {
            let short = ShortRow {
                quantity: row.quantity,
                timing: row.key.field.timing,
                found: row.found.clone(),
            };
            match members.last_mut() {
                Some(last) if last.member == row.member => last.rows.push(short),
                _ => members.push(MemberRows {
                    member: row.member,
                    source: row.key.field.source.clone(),
                    rows: vec![short],
                }),
            }
        }
        let contents = Contents {
            format: Format::V1,
            cutoff: self.cutoff,
            run: self.id.run,
            geometry: self.id.geometry,
            place: first.key.field.place,
            surface: self.surface,
            supports: self.supports.clone(),
            members,
        };
        serde_json::to_string(&contents).map_err(|error| damaged(&error.to_string()))
    }

    fn decode(text: &str) -> Result<Self, OutingError> {
        let contents: Contents =
            serde_json::from_str(text).map_err(|error| OutingError::Kept(error.to_string()))?;
        let node = contents.surface.index;
        let common = (contents.place, contents.run);
        let mut rows = Vec::new();
        for of_member in contents.members {
            for row in of_member.rows {
                let what = (row.quantity, row.timing);
                let field = field_key(&of_member.source, of_member.member, common, what);
                rows.push(Row {
                    member: of_member.member,
                    quantity: row.quantity,
                    key: PhysicalKey { field, node },
                    found: row.found,
                });
            }
        }
        Ok(Self {
            cutoff: contents.cutoff,
            id: EnsembleId {
                run: contents.run,
                geometry: contents.geometry,
                node,
            },
            surface: contents.surface,
            supports: contents.supports,
            rows,
        })
    }
}

fn key(cutoff: UtcHour, geometry: Sha256Digest, node: u32) -> ForecastKey {
    ForecastKey {
        cutoff,
        site: format!("{IFS_GRID}-{node}"),
        site_version: geometry,
        variant: VARIANT.to_owned(),
    }
}

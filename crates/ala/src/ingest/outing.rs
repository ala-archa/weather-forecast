//! Native values of IFS ENS that the outings of the next days rest on.
//!
//! The catalog keeps the fields as the source has sent them. Here one node of them gets
//! its physical keys and the parts that the values play in the outings. Whatever is not
//! there stays in the list with a reason. Nothing is asked of a provider.

mod kept;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::profile::ZERO_CELSIUS_K;
use super::{Excerpt, IFS_COLUMN};
use crate::core::{MEMBERS, NoPart, Part, Sample, Samples, Total, Window, amount_over};
use crate::domain::{
    Access, FieldKey, Geometry, Interval, Level, PhysicalKey, RecordNameError, Sha256Digest,
    SourceId, SourceUnit, Statistic, SurfaceNode, TimeError, Timing, UtcHour, UtcInstant,
    UtcOffset, UtcSecond,
};
use crate::store::{Available, ForecastError, SnapshotStore, StoreError};

pub use self::kept::Kept;

/// Source of the perturbed members, and of the control in the files up to 2026.
pub const IFS_ENSEMBLE: &str = "ifs_ens025";
/// Grid of all products of IFS that are used here.
pub const IFS_GRID: &str = "0p25";

/// The experiment fixes them: three days from 06 to 18 of the local time, and as long as
/// the horizon allows the six hours after that.
const DAYS: u32 = 3;
const START_LOCAL_HOUR: u32 = 6;
const MAIN_H: u32 = 12;
const WITH_RESERVE_H: u32 = 18;

const MILLIMETRES_IN_METRE: f64 = 1000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutingQuantity {
    /// Of the air at 2 m, in degrees Celsius.
    Temperature,
    /// The largest one over a period, in metres per second.
    Gust,
    /// From the start of the run, in millimetres.
    Water,
}

impl OutingQuantity {
    fn variable(self) -> &'static str {
        match self {
            Self::Temperature => "2t",
            Self::Gust => "10fg",
            Self::Water => "tp",
        }
    }

    fn level(self) -> Level {
        match self {
            Self::Temperature => Level::AboveGroundM(2),
            Self::Gust => Level::AboveGroundM(10),
            Self::Water => Level::Surface,
        }
    }

    fn unit(self) -> SourceUnit {
        match self {
            Self::Temperature => SourceUnit::Kelvin,
            Self::Gust => SourceUnit::MetrePerSecond,
            Self::Water => SourceUnit::MetreOfWater,
        }
    }

    /// The value and its error in the units of the outings.
    fn converted(self, value: f64, error: f64) -> (f64, f64) {
        match self {
            Self::Temperature => (value - ZERO_CELSIUS_K, error),
            Self::Gust => (value, error),
            Self::Water => (value * MILLIMETRES_IN_METRE, error * MILLIMETRES_IN_METRE),
        }
    }
}

/// What a value is for its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Instant,
    /// The whole period in one value.
    Interval,
    /// The sum up to the start of the period, it is subtracted.
    AccStart,
    /// The sum up to the end of the period.
    AccEnd,
}

/// One use of a field by an outing. Every member has the same ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Support {
    /// From the local date of the cutoff to that of the outing.
    pub days: u32,
    /// Needed only for the hours after the main ones.
    pub is_reserve: bool,
    pub quantity: OutingQuantity,
    /// What the outing needs.
    pub target: Timing,
    pub role: Role,
    /// Of the field itself. A bound between two periods is one field with two roles.
    pub timing: Timing,
}

/// Why a value is not there. The first reasons say more than the last ones.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Absence {
    /// Several records claim to be this value.
    Conflict,
    /// The last revision is not good. An earlier one is not used in its place.
    Rejected(String),
    /// The field covers another time up to the same end, such as one hour out of three.
    OtherTiming(Timing),
    /// A field of the same member has another run, grid, surface or unit.
    Incompatible(Difference),
    /// The kept bytes are lost or damaged.
    Unreadable(String),
    /// The source has a gap at the node.
    NoValue,
    /// The sum is less than the one before it, by more than packing explains.
    Decreased,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Difference {
    Access,
    Grid,
    Run,
    Surface,
    Unit,
}

/// A value with the revision of the field that it comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Found {
    pub revision: u32,
    pub received_at: UtcInstant,
    pub ready_at: UtcInstant,
    /// Of the kept field with all its nodes.
    pub sha256: Sha256Digest,
    /// Code that has read the field.
    pub parser: String,
    /// In the unit of the source, which is the same for all fields of the quantity.
    pub original: f32,
    /// In the unit of the quantity.
    pub value: f64,
    /// Largest error of packing in the same unit.
    pub error: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The control is 0, whichever product it comes from. The key tells the product.
    pub member: u8,
    pub quantity: OutingQuantity,
    pub key: PhysicalKey,
    pub found: Result<Found, Absence>,
}

/// What all members of one set have in common.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnsembleId {
    pub run: UtcSecond,
    pub geometry: Sha256Digest,
    pub node: u32,
}

#[derive(Debug, Error)]
pub enum OutingError {
    #[error("a field was not available at the cutoff yet")]
    AfterCutoff,
    #[error("{0} has a field of the unknown member {1:?}")]
    UnknownMember(SourceId, Option<u16>),
    #[error("the geometry has no node {0}")]
    UnknownNode(u32),
    #[error(transparent)]
    Name(#[from] RecordNameError),
    #[error(transparent)]
    Time(#[from] TimeError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Forecast(#[from] ForecastError),
    #[error("the kept values cannot be read: {0}")]
    Kept(String),
}

/// A value that an outing needs and does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lost {
    pub member: u8,
    /// With the day, the quantity and the time.
    pub support: Support,
    pub reason: Absence,
}

/// Values of one run at one node for all outings after a cutoff.
#[derive(Debug, Clone, PartialEq)]
pub struct OutingInputs {
    pub cutoff: UtcHour,
    pub id: EnsembleId,
    /// Place of the node and the height of the model there.
    pub surface: SurfaceNode,
    pub supports: Vec<Support>,
    /// By the member, every field once.
    pub rows: Vec<Row>,
}

impl OutingInputs {
    /// Collects the values out of what was known at the cutoff, that is the last
    /// revisions of the fields of IFS. Their order does not matter, and those of other
    /// sources do not take part.
    ///
    /// The control is the member 0 of the ensemble. Only a run without a single such
    /// field has the deterministic run for it.
    pub fn read(
        known: &[Available],
        (cutoff, local): (UtcHour, UtcOffset),
        run: UtcSecond,
        (geometry, node): (&Geometry, u32),
        store: &SnapshotStore,
    ) -> Result<Self, OutingError> {
        if known.iter().any(|one| one.ready_at > cutoff.start().into()) {
            return Err(OutingError::AfterCutoff);
        }
        let mut nodes = geometry.nodes().iter().enumerate();
        let (position, &surface) = nodes
            .find(|(_, one)| one.index == node)
            .ok_or(OutingError::UnknownNode(node))?;
        let ensemble: SourceId = IFS_ENSEMBLE.parse()?;
        let deterministic: SourceId = IFS_COLUMN.source.parse()?;
        for key in known.iter().map(|one| &one.record.key) {
            let is_known = if key.source == ensemble {
                key.member.is_some_and(|member| member < MEMBERS.into())
            } else {
                key.source != deterministic || key.member.is_none()
            };
            if !is_known {
                return Err(OutingError::UnknownMember(key.source.clone(), key.member));
            }
        }
        let has_own_control = known.iter().any(|one| {
            let key = &one.record.key;
            key.source == ensemble && key.run == run && key.member == Some(0)
        });

        let mut fields: HashMap<&FieldKey, Vec<&Available>> = HashMap::new();
        for one in known {
            fields.entry(&one.record.key).or_default().push(one);
        }
        let reader = Reader {
            known,
            fields,
            geometry,
            position,
            store,
        };
        let supports = supports((cutoff, local), run)?;
        let mut wanted: Vec<(OutingQuantity, Timing)> = Vec::new();
        for one in &supports {
            if !wanted.contains(&(one.quantity, one.timing)) {
                wanted.push((one.quantity, one.timing));
            }
        }
        let mut rows = Vec::with_capacity(usize::from(MEMBERS) * wanted.len());
        for member in 0..MEMBERS {
            let source = if member == 0 && !has_own_control {
                &deterministic
            } else {
                &ensemble
            };
            for &(quantity, timing) in &wanted {
                let field = field_key(source, member, (geometry.place(), run), (quantity, timing));
                rows.push(Row {
                    member,
                    quantity,
                    found: reader.find(&field, quantity)?,
                    key: PhysicalKey { field, node },
                });
            }
        }
        Ok(Self {
            cutoff,
            id: EnsembleId {
                run,
                geometry: geometry.id(),
                node,
            },
            surface,
            supports,
            rows,
        })
    }

    /// Values of all members for one use, in the order of the members.
    pub fn rows_of(&self, support: &Support) -> impl Iterator<Item = &Row> {
        let wanted = (support.quantity, support.timing);
        self.rows
            .iter()
            .filter(move |row| (row.quantity, row.key.field.timing) == wanted)
    }

    /// Water of one member over a block, a difference of two sums of the run.
    pub fn water(&self, member: u8, block: Interval) -> Result<Part, NoPart> {
        let rows = self
            .rows
            .iter()
            .filter(|row| (row.member, row.quantity) == (member, OutingQuantity::Water));
        let totals: Vec<_> = rows
            .filter_map(|row| match (&row.found, row.key.field.timing) {
                (Ok(found), Timing::Over(interval, _)) => Some(Total {
                    origin: member,
                    interval,
                    amount: found.value,
                    error: found.error,
                }),
                _ => None,
            })
            .collect();
        amount_over(&member, block, &totals)
    }

    /// Everything that the outings of all days have to do without, by the use and then by
    /// the member. A bound of two periods is there for each of them.
    pub fn losses(&self) -> Vec<Lost> {
        let mut losses = Vec::new();
        for &support in &self.supports {
            for row in self.rows_of(&support) {
                let reason = match (&row.found, support.role, support.target) {
                    (Err(reason), ..) => reason.clone(),
                    (Ok(_), Role::AccEnd, Timing::Over(block, _))
                        if matches!(self.water(row.member, block), Err(NoPart::Negative(_))) =>
                    {
                        Absence::Decreased
                    }
                    _ => continue,
                };
                losses.push(Lost {
                    member: row.member,
                    support,
                    reason,
                });
            }
        }
        losses
    }

    /// The same values for a check of whole outings. Absent ones are simply not there,
    /// the reasons are in the rows and in the answer of `water`.
    pub fn samples(&self) -> Samples<EnsembleId> {
        let mut samples = Samples {
            temperature: Vec::new(),
            gust: Vec::new(),
            water: Vec::new(),
        };
        for row in &self.rows {
            let Ok(found) = &row.found else { continue };
            match (row.quantity, row.key.field.timing) {
                (OutingQuantity::Temperature, Timing::Instant(time)) => {
                    samples
                        .temperature
                        .push(self.sample(row.member, time, found.value));
                }
                (OutingQuantity::Gust, Timing::Over(block, _)) => {
                    samples
                        .gust
                        .push(self.sample(row.member, block, found.value));
                }
                _ => {}
            }
        }
        for support in self.supports.iter().filter(|one| one.role == Role::AccEnd) {
            let Timing::Over(block, _) = support.target else {
                continue;
            };
            for member in 0..MEMBERS {
                if let Ok(part) = self.water(member, block) {
                    samples.water.push(self.sample(member, block, part.amount));
                }
            }
        }
        samples
    }

    fn sample<T>(&self, member: u8, time: T, value: f64) -> Sample<EnsembleId, T> {
        Sample {
            origin: self.id,
            member: Some(member),
            time,
            value,
        }
    }
}

/// Key of a field of IFS. The deterministic run has no number of a member.
fn field_key(
    source: &SourceId,
    member: u8,
    (place, run): (Sha256Digest, UtcSecond),
    (quantity, timing): (OutingQuantity, Timing),
) -> FieldKey {
    let is_ensemble = source.to_string() == IFS_ENSEMBLE;
    FieldKey {
        source: source.clone(),
        access: Access::NativeGrib,
        grid: IFS_GRID.to_owned(),
        place,
        run,
        member: is_ensemble.then_some(member.into()),
        variable: quantity.variable().to_owned(),
        level: quantity.level(),
        timing,
    }
}

/// Uses of the fields of a run by the outings after a cutoff, by the day and the
/// quantity. The reserve of the last day is beyond the horizon and has none.
fn supports(
    (cutoff, local): (UtcHour, UtcOffset),
    run: UtcSecond,
) -> Result<Vec<Support>, TimeError> {
    let total = |end: UtcSecond| -> Result<Timing, TimeError> {
        Ok(Timing::Over(Interval::new(run, end)?, Statistic::Sum))
    };
    let mut all = Vec::new();
    for days in 1..=DAYS {
        let window = |hours| Window::after(cutoff, local, days, START_LOCAL_HOUR, hours);
        let Some(main) = window(MAIN_H) else {
            continue;
        };
        let whole = window(WITH_RESERVE_H).unwrap_or(main);
        let mut add = |quantity: OutingQuantity,
                       end: UtcSecond,
                       target: Timing,
                       role: Role,
                       timing: Timing| {
            all.push(Support {
                days,
                is_reserve: end > main.interval().end(),
                quantity,
                target,
                role,
                timing,
            });
        };
        for time in whole.moments() {
            let timing = Timing::Instant(time);
            add(
                OutingQuantity::Temperature,
                time,
                timing,
                Role::Instant,
                timing,
            );
        }
        for block in whole.blocks() {
            let timing = Timing::Over(block, Statistic::Max);
            add(
                OutingQuantity::Gust,
                block.end(),
                timing,
                Role::Interval,
                timing,
            );
        }
        for block in whole.blocks() {
            let target = Timing::Over(block, Statistic::Sum);
            for (role, bound) in [(Role::AccStart, block.start()), (Role::AccEnd, block.end())] {
                add(
                    OutingQuantity::Water,
                    block.end(),
                    target,
                    role,
                    total(bound)?,
                );
            }
        }
    }
    Ok(all)
}

struct Reader<'a> {
    known: &'a [Available],
    fields: HashMap<&'a FieldKey, Vec<&'a Available>>,
    geometry: &'a Geometry,
    /// Of the value in the excerpts.
    position: usize,
    store: &'a SnapshotStore,
}

impl Reader<'_> {
    /// Fails only when the store does not work at all, a lost field is an absence.
    fn find(
        &self,
        key: &FieldKey,
        quantity: OutingQuantity,
    ) -> Result<Result<Found, Absence>, StoreError> {
        let field = match self.fields.get(key).map(Vec::as_slice) {
            Some(&[field]) => field,
            Some(_) => return Ok(Err(Absence::Conflict)),
            None => return Ok(Err(self.nearest_reason(key))),
        };
        let record = &field.record;
        if let Some(reason) = &record.rejection {
            return Ok(Err(Absence::Rejected(reason.clone())));
        }
        if record.geometry != self.geometry.id() {
            return Ok(Err(Absence::Incompatible(Difference::Surface)));
        }
        if record.unit != quantity.unit() {
            return Ok(Err(Absence::Incompatible(Difference::Unit)));
        }
        let bytes = match self.store.object(record.sha256) {
            Ok(bytes) => bytes,
            Err(error @ (StoreError::MissingObject(_) | StoreError::DamagedObject(_))) => {
                return Ok(Err(Absence::Unreadable(error.to_string())));
            }
            Err(error) => return Err(error),
        };
        let excerpt = match Excerpt::decode(&bytes) {
            Ok(excerpt) if excerpt.values().len() == self.geometry.nodes().len() => excerpt,
            Ok(_) => return Ok(Err(Absence::Unreadable("other nodes".to_owned()))),
            Err(error) => return Ok(Err(Absence::Unreadable(error.to_string()))),
        };
        let value = excerpt.values().get(self.position).copied().flatten();
        Ok(value.ok_or(Absence::NoValue).map(|original| {
            let (value, error) = quantity.converted(original.into(), excerpt.packing_error());
            Found {
                revision: field.revision,
                received_at: record.received_at,
                ready_at: field.ready_at,
                sha256: record.sha256,
                parser: record.parser.clone(),
                original,
                value,
                error,
            }
        }))
    }

    /// What the member has instead of the field up to the same end.
    fn nearest_reason(&self, wanted: &FieldKey) -> Absence {
        let end = |timing| match timing {
            Timing::Instant(time) => time,
            Timing::Over(interval, _) => interval.end(),
        };
        let keys = self.known.iter().map(|one| &one.record.key);
        keys.filter(|key| {
            (&key.source, key.member, &key.variable, key.level)
                == (
                    &wanted.source,
                    wanted.member,
                    &wanted.variable,
                    wanted.level,
                )
                && end(key.timing) == end(wanted.timing)
        })
        .map(|key| {
            if key.run != wanted.run {
                Absence::Incompatible(Difference::Run)
            } else if key.access != wanted.access {
                Absence::Incompatible(Difference::Access)
            } else if (&key.grid, key.place) != (&wanted.grid, wanted.place) {
                Absence::Incompatible(Difference::Grid)
            } else {
                Absence::OtherTiming(key.timing)
            }
        })
        .min()
        .unwrap_or(Absence::Missing)
    }
}

//! Typed physical values and data states. No OS clock, network or SQL here.
//!
//! Every quantity has its own type, so mixing them up does not compile:
//!
//! ```
//! use ala::domain::{Pressure, PressureUnit};
//! fn station(p: Pressure) -> f64 { p.hpa() }
//! station(Pressure::new(669.5, PressureUnit::HPa).unwrap());
//! ```
//!
//! ```compile_fail,E0308
//! use ala::domain::{Pressure, SpeedUnit, WindSpeed};
//! fn station(p: Pressure) -> f64 { p.hpa() }
//! station(WindSpeed::new(5.0, SpeedUnit::MetersPerSecond).unwrap());
//! ```

mod codes;
mod digest;
mod field;
mod geometry;
mod message;
mod pressure;
mod reading;
mod record;
mod release;
mod snapshot;
mod station;
mod suspicion;
mod text;
mod time;
mod version;
mod wind;

pub use self::codes::{CodeError, Flags, Phase, SnowState};
pub use self::digest::{DigestError, Sha256Digest};
pub use self::field::{Access, Ensemble, Family, FieldKey, FieldRecord, FieldSeries, PhysicalKey};
pub use self::geometry::{Geometry, GeometryError, HeightCorrection, SurfaceNode};
pub use self::message::{GridNode, Level, Message, SourceUnit, SourceUnitError, Statistic, Timing};
pub use self::pressure::{Pressure, PressureError, PressureUnit};
pub use self::reading::{Gap, Quality, QualityError, Reading};
pub use self::record::{Origin, Record, RecordKey, RecordNameError, SourceId};
pub use self::release::{Mode, Seq, SeqError, StreamId, StreamIdError};
pub use self::snapshot::{Excluded, Exclusion, Input, SNAPSHOT_SCHEMA, Snapshot, SnapshotContext};
pub use self::station::{StationSample, StationSeries};
pub use self::suspicion::{Suspicion, SuspicionError};
pub(crate) use self::text::{is_name, serde_as_text};
pub use self::time::{Interval, TimeError, UtcHour, UtcInstant, UtcOffset, UtcSecond};
pub(crate) use self::version::last_versions;
pub use self::wind::{SpeedUnit, WindError, WindFrom, WindSpeed, WindVector};

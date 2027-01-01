use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;

use serde::de::value::MapAccessDeserializer;
use serde::de::{IntoDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use super::{MAX_HOURS, MIN_HOURS, OBJECT_MAX_BYTES, ObjectEntry, ObjectId};
use crate::PACKAGE_SCHEMA;
use crate::domain::{Mode, Seq, Sha256Digest, SourceId, StreamId, UtcHour, UtcInstant, is_name};
use crate::geo::{Grid, PIXEL_M, SIDE, Zone};

pub const MANIFEST_MAX_BYTES: usize = 65_536;

const MAX_SOURCES: usize = 80;
const NAME_MAX_LEN: usize = 80;
const NANOS_PER_SECOND: i128 = 1_000_000_000;
const NANOS_PER_HOUR: i128 = 3600 * NANOS_PER_SECOND;

/// One model run used in a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRun {
    pub id: SourceId,
    pub init: UtcInstant,
    pub ready: UtcInstant,
}

/// Everything in a manifest except its objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub mode: Mode,
    pub stream: StreamId,
    pub seq: Seq,
    /// Start of the first hour, also the cutoff of the inputs.
    pub anchor: UtcHour,
    pub generated: UtcInstant,
    pub grid: Grid,
    pub algorithm: String,
    pub terrain: String,
    /// What has brought the shape of the ground into the wind, absent when nothing has.
    pub wind: Option<String>,
    pub sources: Vec<SourceRun>,
}

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("manifest has {0} bytes, at most {MANIFEST_MAX_BYTES} are allowed")]
    TooLarge(usize),
    #[error("manifest does not follow the schema")]
    Json(#[from] serde_json::Error),
    #[error("package format {0} is not supported")]
    Schema(u32),
    #[error("grid is not of format {PACKAGE_SCHEMA}")]
    Grid,
    #[error("{0} is not a valid name")]
    Name(&'static str),
    #[error("{0} hours are not from {MIN_HOURS} to {MAX_HOURS}")]
    Hours(u32),
    #[error("cutoff differs from anchor")]
    Cutoff,
    #[error("release was generated before its cutoff")]
    Generated,
    #[error("{0} sources are not from 1 to {MAX_SOURCES}")]
    SourceCount(usize),
    #[error("run of {0} was not ready between its start and the cutoff")]
    SourceTime(SourceId),
    #[error("run of {0} is listed twice")]
    RepeatedSource(SourceId),
    #[error("{actual} objects instead of {expected}")]
    ObjectCount { expected: usize, actual: usize },
    #[error("{actual} stands in the place of {expected}")]
    ObjectOrder {
        expected: ObjectId,
        actual: ObjectId,
    },
    #[error("sizes of {0} are not allowed")]
    ObjectSize(ObjectId),
}

/// What this node accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub mode: Mode,
    pub stream: StreamId,
    pub grid: Grid,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AdmissionError {
    #[error("{0} releases are not accepted here")]
    Mode(Mode),
    #[error("release belongs to stream {0}")]
    Stream(StreamId),
    #[error("release has another grid")]
    Grid,
    #[error("release was generated in the future, at {0}")]
    Future(UtcInstant),
    #[error("all hours of the release have passed")]
    Expired,
}

/// Valid manifest together with the exact bytes it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    body: Vec<u8>,
    sha256: Sha256Digest,
    release: Draft,
    objects: Vec<ObjectEntry>,
}

impl Manifest {
    pub fn parse(body: Vec<u8>) -> Result<Self, ManifestError> {
        if body.len() > MANIFEST_MAX_BYTES {
            return Err(ManifestError::TooLarge(body.len()));
        }
        let Object(json) = serde_json::from_slice::<Object<Body>>(&body)?;
        if json.schema != PACKAGE_SCHEMA {
            return Err(ManifestError::Schema(json.schema));
        }
        let grid = json.grid.0.check()?;
        let names = [("algorithm", &json.algorithm), ("terrain", &json.terrain)];
        let wind = json.wind.iter().map(|wind| ("wind", wind));
        for (field, name) in names.into_iter().chain(wind) {
            if !is_name(name, NAME_MAX_LEN, b"_.-") {
                return Err(ManifestError::Name(field));
            }
        }
        if json.cutoff != json.anchor {
            return Err(ManifestError::Cutoff);
        }
        let cutoff = json.cutoff.start().into();
        if json.generated < cutoff {
            return Err(ManifestError::Generated);
        }
        let sources: Vec<_> = json.sources.into_iter().map(|source| source.0).collect();
        check_sources(&sources, cutoff)?;
        let objects: Vec<_> = json.objects.into_iter().map(|object| object.0).collect();
        check_objects(&objects, json.hours)?;
        Ok(Self {
            sha256: Sha256Digest::of(&body),
            body,
            release: Draft {
                mode: json.kind,
                stream: json.stream,
                seq: json.seq,
                anchor: json.anchor,
                generated: json.generated,
                grid,
                algorithm: json.algorithm,
                terrain: json.terrain,
                wind: json.wind,
                sources,
            },
            objects,
        })
    }

    /// Writes a manifest that every reader of this format accepts.
    pub fn build(release: Draft, objects: Vec<ObjectEntry>) -> Result<Self, ManifestError> {
        let hours = objects.len().saturating_sub(1);
        let json = Body {
            schema: PACKAGE_SCHEMA,
            kind: release.mode,
            stream: release.stream,
            seq: release.seq,
            anchor: release.anchor,
            cutoff: release.anchor,
            generated: release.generated,
            hours: u32::try_from(hours).unwrap_or(u32::MAX),
            grid: Object(GridBody {
                epsg: release.grid.zone().epsg(),
                west: release.grid.west(),
                north: release.grid.north(),
                size: PIXEL_M,
                cols: SIDE,
                rows: SIDE,
            }),
            algorithm: release.algorithm,
            terrain: release.terrain,
            wind: release.wind,
            sources: release.sources.into_iter().map(Object).collect(),
            objects: objects.into_iter().map(Object).collect(),
        };
        Self::parse(serde_json::to_vec(&json)?)
    }

    /// Exact bytes to store and to send.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Digest of the exact bytes.
    pub fn sha256(&self) -> Sha256Digest {
        self.sha256
    }

    pub fn release(&self) -> &Draft {
        &self.release
    }

    /// `static` and then every hour in order.
    pub fn objects(&self) -> &[ObjectEntry] {
        &self.objects
    }

    pub fn hours(&self) -> usize {
        self.objects.len() - 1
    }

    /// Checks that a new release may be taken by this node now.
    ///
    /// The caller must trust its clock. The number and the anchor are compared with
    /// the previous release by the store.
    pub fn admit(
        &self,
        expected: &Expected,
        now: UtcInstant,
        clock_error_s: u32,
    ) -> Result<(), AdmissionError> {
        let release = &self.release;
        if release.mode != expected.mode {
            return Err(AdmissionError::Mode(release.mode));
        }
        if release.stream != expected.stream {
            return Err(AdmissionError::Stream(release.stream.clone()));
        }
        if release.grid != expected.grid {
            return Err(AdmissionError::Grid);
        }
        let ahead = release.generated.nanos_since(now);
        if ahead > i128::from(clock_error_s) * NANOS_PER_SECOND {
            return Err(AdmissionError::Future(release.generated));
        }
        let hours = self.hours() as i128;
        if now.nanos_since(release.anchor.start().into()) >= hours * NANOS_PER_HOUR {
            return Err(AdmissionError::Expired);
        }
        Ok(())
    }
}

fn check_sources(sources: &[SourceRun], cutoff: UtcInstant) -> Result<(), ManifestError> {
    if !(1..=MAX_SOURCES).contains(&sources.len()) {
        return Err(ManifestError::SourceCount(sources.len()));
    }
    let mut seen = HashSet::new();
    for source in sources {
        if source.init > source.ready || source.ready > cutoff {
            return Err(ManifestError::SourceTime(source.id.clone()));
        }
        if !seen.insert((&source.id, source.init)) {
            return Err(ManifestError::RepeatedSource(source.id.clone()));
        }
    }
    Ok(())
}

fn check_objects(objects: &[ObjectEntry], hours: u32) -> Result<(), ManifestError> {
    if !(MIN_HOURS..=MAX_HOURS).contains(&hours) {
        return Err(ManifestError::Hours(hours));
    }
    let expected = hours as usize + 1;
    if objects.len() != expected {
        return Err(ManifestError::ObjectCount {
            expected,
            actual: objects.len(),
        });
    }
    for (object, expected) in objects.iter().zip((0..).map_while(ObjectId::at)) {
        if object.id != expected {
            return Err(ManifestError::ObjectOrder {
                expected,
                actual: object.id,
            });
        }
        if !(1..=OBJECT_MAX_BYTES).contains(&object.bytes)
            || object.raw_bytes != object.id.raw_bytes()
        {
            return Err(ManifestError::ObjectSize(object.id));
        }
    }
    Ok(())
}

/// The JSON document as it is written.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    schema: u32,
    #[serde(deserialize_with = "mode_from_text")]
    kind: Mode,
    stream: StreamId,
    seq: Seq,
    anchor: UtcHour,
    cutoff: UtcHour,
    generated: UtcInstant,
    hours: u32,
    grid: Object<GridBody>,
    algorithm: String,
    terrain: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    wind: Option<String>,
    sources: Vec<Object<SourceRun>>,
    objects: Vec<Object<ObjectEntry>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GridBody {
    epsg: u32,
    west: u32,
    north: u32,
    size: u32,
    cols: u32,
    rows: u32,
}

impl GridBody {
    fn check(&self) -> Result<Grid, ManifestError> {
        let fixed = (self.size, self.cols, self.rows) == (PIXEL_M, SIDE, SIDE);
        let inside = (100_000..=900_000).contains(&self.west) && self.north <= 10_000_000;
        match Zone::from_epsg(self.epsg) {
            Some(zone) if fixed && inside => Ok(Grid::new(zone, self.west, self.north)),
            _ => Err(ManifestError::Grid),
        }
    }
}

/// A value that may be left out, but not replaced by `null`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

/// A plain enum would also be read from `{"synthetic": null}`.
fn mode_from_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Mode, D::Error> {
    let text = String::deserialize(deserializer)?;
    Mode::deserialize(text.into_deserializer())
}

/// A structure read only from a JSON object. By itself it would also be read from
/// an array of its values, which the schema forbids.
#[derive(Serialize)]
#[serde(transparent)]
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyMap<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Object<T>, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(OnlyMap(PhantomData))
    }
}

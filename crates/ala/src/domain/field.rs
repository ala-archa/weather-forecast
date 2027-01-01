use serde::{Deserialize, Serialize};

use super::{Level, Sha256Digest, SourceId, SourceUnit, Timing, UtcInstant, UtcSecond};

/// Kind of the product. The same model gives other values through another way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Fields of the model as its centre publishes them.
    NativeGrib,
    /// One run through a provider that may have converted the values, from its API or from the
    /// files behind it.
    SingleRunApi,
    /// Archive of values with a fixed age, for the evaluation only.
    PreviousRunsApi,
}

/// Which field of a model this is, without the revision.
///
/// Together with the revision it is the only key of the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FieldKey {
    /// Name from the list of sources, it stands for the provider and the product.
    pub source: SourceId,
    pub access: Access,
    /// Version of the grid as the source names it, a UUID for ICON.
    pub grid: String,
    /// Nodes of the field, see `Geometry::place`.
    pub place: Sha256Digest,
    /// Start of the model run that was asked for.
    pub run: UtcSecond,
    /// Member of an ensemble, zero is the control one.
    pub member: Option<u16>,
    pub variable: String,
    pub level: Level,
    pub timing: Timing,
}

/// One value of a model: a field at one node. All revisions of the value share it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PhysicalKey {
    pub field: FieldKey,
    /// Index in the native grid of the model.
    pub node: u32,
}

/// Description of a received field, its bytes are stored separately.
///
/// There is deliberately no time of readiness: only the catalog may assign it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldRecord {
    pub key: FieldKey,
    /// Nodes with their heights, see `Geometry::id`.
    pub geometry: Sha256Digest,
    pub unit: SourceUnit,
    /// Absent when the source does not tell it.
    pub model_version: Option<String>,
    /// Version of the code that has made the stored bytes from the received ones.
    pub parser: String,
    pub uri: String,
    /// According to the provider, says nothing about the arrival.
    pub published_at: Option<UtcInstant>,
    /// When this field was first noticed at the provider.
    pub first_seen: UtcInstant,
    pub received_at: UtcInstant,
    pub decoded_at: UtcInstant,
    pub sha256: Sha256Digest,
    pub bytes: u64,
    /// Why the field must not be used. A failed download is not a reason, nothing was
    /// received then.
    pub rejection: Option<String>,
}

/// What stays the same from run to run. Errors of different series must not be mixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldSeries {
    pub source: SourceId,
    pub access: Access,
    pub grid: String,
    /// With the heights: a new model surface starts a new series.
    pub geometry: Sha256Digest,
}

impl FieldRecord {
    pub fn series(&self) -> FieldSeries {
        FieldSeries {
            source: self.key.source.clone(),
            access: self.key.access,
            grid: self.key.grid.clone(),
            geometry: self.geometry,
        }
    }
}

/// Models that are one voice of the forecast together, however many grids they have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Gfs,
    Icon,
    Ifs,
}

impl Family {
    pub const ALL: [Self; 3] = [Self::Gfs, Self::Icon, Self::Ifs];

    /// Family of a deterministic source. A model that has no voice has no family.
    pub fn of(source: &SourceId) -> Option<Self> {
        match source.to_string().as_str() {
            "gfs025" => Some(Self::Gfs),
            "icon13" => Some(Self::Icon),
            "ifs025" | "ifs_o1280" => Some(Self::Ifs),
            _ => None,
        }
    }
}

/// Runs of one model from slightly different starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Ensemble {
    #[serde(rename = "gefs025")]
    Gefs025,
    #[serde(rename = "ifs_ens025")]
    IfsEns025,
}

impl Ensemble {
    pub const ALL: [Self; 2] = [Self::Gefs025, Self::IfsEns025];

    pub fn source(self) -> &'static str {
        match self {
            Self::Gefs025 => "gefs025",
            Self::IfsEns025 => "ifs_ens025",
        }
    }

    /// Of the deterministic model that the members differ from.
    pub fn family(self) -> Family {
        match self {
            Self::Gefs025 => Family::Gfs,
            Self::IfsEns025 => Family::Ifs,
        }
    }

    /// Number of the members with the control, which is the member 0.
    pub const fn members(self) -> usize {
        match self {
            Self::Gefs025 => 31,
            Self::IfsEns025 => 51,
        }
    }
}

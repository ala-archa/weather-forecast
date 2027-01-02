//! Node configuration, fully checked before anything starts.
//!
//! Relative paths are resolved against the file they are written in.

mod check;
mod edge;
mod lab;
mod project;
mod temp_eval;
mod valley;
mod window_eval;
mod yaml;
mod zones;

use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

pub use self::edge::{DepartureMarks, EdgeLocal, EdgeMap, EdgeSettings, EdgeSync, LocalUrl};
pub use self::lab::{
    EDGE_ADDRESS, EDGE_HOST, Egress, LabLimits, LabLink, LabSettings, STATION_INSTANCE, SYNC_PORT,
    VALLEY_ADDRESS,
};
pub use self::project::{
    Algorithm, Area, Clock, Forecast, Ice, ProjectSettings, ShadowModel, Station, Terrain,
    UnknownOffset,
};
pub use self::temp_eval::{EvalHistory, EvalMode, EvalReport, TempEval};
pub use self::valley::{
    Mirrors, Originals, ReliefWind, ValleyLink, ValleyNetwork, ValleySettings, ValleySources,
    ValleyTerrain,
};
pub use self::window_eval::{WindowEval, WindowExperiment, is_fit_set_name};

use crate::domain::{Mode, Sha256Digest, SnapshotContext, StreamId};

/// One violation, never quoting values that may hold credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub file: PathBuf,
    /// Dotted path of the field, absent when the file as a whole is unusable.
    pub field: Option<String>,
    pub reason: String,
}

impl Problem {
    fn new(file: &Path, field: Option<&str>, reason: impl fmt::Display) -> Self {
        Self {
            file: file.to_owned(),
            field: field.map(str::to_owned),
            reason: reason.to_string(),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.file.display())?;
        if let Some(field) = &self.field {
            write!(f, "{field}: ")?;
        }
        f.write_str(&self.reason)
    }
}

/// Every problem found in the whole set of files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub problems: Vec<Problem>,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, problem) in self.problems.iter().enumerate() {
            if index > 0 {
                f.write_str("\n")?;
            }
            problem.fmt(f)?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}

/// Checked settings together with the digests of their files.
#[derive(Debug, Clone)]
pub struct Loaded<T> {
    pub project: ProjectSettings,
    pub node: T,
    /// Exact contents of the project file, it holds no secrets.
    pub project_bytes: Vec<u8>,
    pub project_digest: Sha256Digest,
    pub node_digest: Sha256Digest,
    /// Present only on the test stand.
    pub lab: Option<LabRun>,
}

/// What a node has to know about the stand it runs on.
#[derive(Debug, Clone)]
pub struct LabRun {
    pub digest: Sha256Digest,
    pub clock_file: PathBuf,
    pub inputs_dir: PathBuf,
    pub models_dir: PathBuf,
    /// Heights in metres and percents of ice in the cells of the product.
    pub terrain: PathBuf,
    pub ice: PathBuf,
}

/// Directory with the releases of later streams, each in a directory of its name.
const CHANNELS: &str = "channels";

/// What the settings of both nodes have in common.
pub trait NodeSettings {
    fn mode(&self) -> Mode;
    /// Of the releases. It is bound to the grid, another grid needs another stream.
    fn stream(&self) -> &StreamId;
    /// The stream that the state directory was made for. The observations and everything
    /// else in it that does not depend on the grid go on under this name.
    fn state_stream(&self) -> &StreamId;
    fn root(&self) -> &Path;
    fn clock_synced_file(&self) -> Option<&Path>;

    /// Every stream with events of this directory, the present one first.
    fn streams(&self) -> Vec<&StreamId> {
        let mut streams = vec![self.stream(), self.state_stream()];
        streams.dedup();
        streams
    }

    /// Where the releases are. Those of a stream that came later have a place of their own,
    /// so that the program of the earlier one finds its releases and numbers untouched.
    fn channel_root(&self) -> PathBuf {
        if self.stream() == self.state_stream() {
            self.root().to_owned()
        } else {
            self.root().join(CHANNELS).join(self.stream().as_str())
        }
    }
}

impl NodeSettings for ValleySettings {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn stream(&self) -> &StreamId {
        &self.stream
    }

    fn state_stream(&self) -> &StreamId {
        &self.state_stream
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn clock_synced_file(&self) -> Option<&Path> {
        self.clock_synced_file.as_deref()
    }
}

impl NodeSettings for EdgeSettings {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn stream(&self) -> &StreamId {
        &self.stream
    }

    fn state_stream(&self) -> &StreamId {
        &self.state_stream
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn clock_synced_file(&self) -> Option<&Path> {
        self.clock_synced_file.as_deref()
    }
}

impl<T: NodeSettings> Loaded<T> {
    /// Versions and settings that a calculation depends on.
    pub fn snapshot_context(&self) -> SnapshotContext {
        SnapshotContext {
            mode: self.node.mode(),
            algorithm: self.project.forecast.algorithm.id().to_owned(),
            terrain: self.project.area.terrain.id().to_owned(),
            ice: self.project.area.ice.id().to_owned(),
            calibration: None,
            project_sha256: self.project_digest,
            node_sha256: self.node_digest,
            lab_sha256: self.lab.as_ref().map(|lab| lab.digest),
        }
    }
}

pub fn load_valley(project: &Path, valley: &Path) -> Result<Loaded<ValleySettings>, ConfigError> {
    let loaded = load(project, valley, valley::check)?;
    project::check_for_valley(project, &loaded.project)
        .map_err(|problems| ConfigError { problems })?;
    Ok(loaded)
}

pub fn load_edge(project: &Path, edge: &Path) -> Result<Loaded<EdgeSettings>, ConfigError> {
    load(project, edge, edge::check)
}

pub fn load_lab(project: &Path, lab: &Path) -> Result<Loaded<LabSettings>, ConfigError> {
    load(project, lab, lab::check)
}

/// The file is separate, so that a mistake in it stops nothing but the evaluation.
pub fn load_temp_eval(file: &Path) -> Result<TempEval, ConfigError> {
    let loaded = load_file(file, temp_eval::check);
    let (settings, _) = loaded.map_err(|problems| ConfigError { problems })?;
    Ok(settings)
}

/// Settings with the digest of their file, a mistake in it stops only this experiment.
pub fn load_window_eval(file: &Path) -> Result<(WindowEval, Sha256Digest), ConfigError> {
    let loaded = load_file(file, window_eval::check);
    let (settings, checked) = loaded.map_err(|problems| ConfigError { problems })?;
    Ok((settings, checked.digest))
}

/// Valley settings as they apply on the test stand.
pub fn load_valley_in_lab(
    project: &Path,
    valley: &Path,
    lab: &Path,
) -> Result<Loaded<ValleySettings>, ConfigError> {
    overlay(load_valley(project, valley), lab, LabSettings::apply_valley)
}

/// Edge settings as they apply on the test stand.
pub fn load_edge_in_lab(
    project: &Path,
    edge: &Path,
    lab: &Path,
) -> Result<Loaded<EdgeSettings>, ConfigError> {
    overlay(load_edge(project, edge), lab, LabSettings::apply_edge)
}

fn overlay<T>(
    loaded: Result<Loaded<T>, ConfigError>,
    lab_file: &Path,
    apply: fn(&LabSettings, &mut T),
) -> Result<Loaded<T>, ConfigError> {
    match (loaded, load_file(lab_file, lab::check)) {
        (Ok(mut loaded), Ok((lab, file))) => {
            lab.apply_project(&mut loaded.project);
            apply(&lab, &mut loaded.node);
            loaded.lab = Some(LabRun {
                digest: file.digest,
                clock_file: lab.clock_file(),
                inputs_dir: lab.inputs_dir(),
                models_dir: lab.models_dir(),
                terrain: lab.terrain,
                ice: lab.ice,
            });
            Ok(loaded)
        }
        (loaded, lab) => Err(ConfigError {
            problems: [loaded.err().map(|error| error.problems), lab.err()]
                .into_iter()
                .flatten()
                .flatten()
                .collect(),
        }),
    }
}

fn load<Raw: DeserializeOwned, T>(
    project_file: &Path,
    node_file: &Path,
    check_node: fn(&Path, Raw) -> Result<T, Vec<Problem>>,
) -> Result<Loaded<T>, ConfigError> {
    let project = load_file(project_file, project::check);
    let node = load_file(node_file, check_node);
    match (project, node) {
        (Ok((project, project_file)), Ok((node, node_file))) => Ok(Loaded {
            project,
            node,
            project_bytes: project_file.bytes,
            project_digest: project_file.digest,
            node_digest: node_file.digest,
            lab: None,
        }),
        (project, node) => Err(ConfigError {
            problems: [project.err(), node.err()]
                .into_iter()
                .flatten()
                .flatten()
                .collect(),
        }),
    }
}

/// Contents of a file that passed every check.
struct Checked {
    digest: Sha256Digest,
    bytes: Vec<u8>,
}

fn load_file<Raw: DeserializeOwned, T>(
    file: &Path,
    check: fn(&Path, Raw) -> Result<T, Vec<Problem>>,
) -> Result<(T, Checked), Vec<Problem>> {
    let document = yaml::read(file).map_err(|reason| vec![Problem::new(file, None, reason)])?;
    let checked = Checked {
        digest: document.digest,
        bytes: document.bytes,
    };
    Ok((check(file, document.value)?, checked))
}

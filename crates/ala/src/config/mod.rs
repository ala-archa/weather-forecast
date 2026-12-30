//! Node configuration, fully checked before anything starts.
//!
//! Relative paths are resolved against the file they are written in.

mod check;
mod edge;
mod lab;
mod project;
mod valley;
mod yaml;

use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

pub use self::edge::{EdgeLocal, EdgeMap, EdgeSettings, EdgeSync, LocalUrl};
pub use self::lab::{Egress, LabLimits, LabLink, LabSettings};
pub use self::project::{
    Algorithm, Area, Clock, Ensemble, Family, Forecast, Ice, ProjectSettings, ShadowModel, Station,
    Terrain,
};
pub use self::valley::{ValleyLink, ValleyNetwork, ValleySettings};
pub use self::yaml::FileDigest;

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
    pub project_digest: FileDigest,
    pub node_digest: FileDigest,
}

pub fn load_valley(project: &Path, valley: &Path) -> Result<Loaded<ValleySettings>, ConfigError> {
    load(project, valley, valley::check)
}

pub fn load_edge(project: &Path, edge: &Path) -> Result<Loaded<EdgeSettings>, ConfigError> {
    load(project, edge, edge::check)
}

pub fn load_lab(project: &Path, lab: &Path) -> Result<Loaded<LabSettings>, ConfigError> {
    load(project, lab, lab::check)
}

fn load<Raw: DeserializeOwned, T>(
    project_file: &Path,
    node_file: &Path,
    check_node: fn(&Path, Raw) -> Result<T, Vec<Problem>>,
) -> Result<Loaded<T>, ConfigError> {
    let project = load_file(project_file, project::check);
    let node = load_file(node_file, check_node);
    match (project, node) {
        (Ok((project, project_digest)), Ok((node, node_digest))) => Ok(Loaded {
            project,
            node,
            project_digest,
            node_digest,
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

fn load_file<Raw: DeserializeOwned, T>(
    file: &Path,
    check: fn(&Path, Raw) -> Result<T, Vec<Problem>>,
) -> Result<(T, FileDigest), Vec<Problem>> {
    let document = yaml::read(file).map_err(|reason| vec![Problem::new(file, None, reason)])?;
    Ok((check(file, document.value)?, document.digest))
}

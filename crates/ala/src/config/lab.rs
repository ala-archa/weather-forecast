use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::Problem;
use super::check::Check;
use crate::domain::{Mode, StreamId, UtcSecond};

/// Overrides of the isolated test stand.
#[derive(Debug, Clone)]
pub struct LabSettings {
    pub mode: Mode,
    pub stream: StreamId,
    pub root: PathBuf,
    pub egress: Egress,
    pub clock_utc: UtcSecond,
    pub terrain: PathBuf,
    pub ice: PathBuf,
    pub valley: LabLimits,
    pub edge: LabLimits,
    pub link: LabLink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Egress {
    Deny,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabLimits {
    pub threads: u32,
    pub memory_mib: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabLink {
    pub rate_bps: u32,
    pub rtt_ms: u32,
    pub fail_after_blocks: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Raw {
    version: u32,
    mode: Mode,
    stream: String,
    root: PathBuf,
    egress: Egress,
    clock_utc: String,
    terrain: PathBuf,
    ice: PathBuf,
    valley: LabLimits,
    edge: LabLimits,
    link: LabLink,
}

pub(super) fn check(file: &Path, raw: Raw) -> Result<LabSettings, Vec<Problem>> {
    let mut check = Check::new(file);
    check.version(raw.version);
    check.ensure(
        raw.mode == Mode::Synthetic,
        "mode",
        "must be synthetic in the lab profile",
    );
    let stream = check.stream(&raw.stream);
    let root = check.root(&raw.root);
    let clock_utc = check.parsed("clock_utc", raw.clock_utc.parse());
    let terrain = check.path("terrain", &raw.terrain);
    let ice = check.path("ice", &raw.ice);
    check.range("valley.threads", raw.valley.threads, 1..=1024);
    check.range("valley.memory_mib", raw.valley.memory_mib, 512..=1_048_576);
    check.range("edge.threads", raw.edge.threads, 1..=1024);
    check.range("edge.memory_mib", raw.edge.memory_mib, 64..=1_048_576);
    check.range("link.rate_bps", raw.link.rate_bps, 8_000..=80_000_000);
    check.range("link.rtt_ms", raw.link.rtt_ms, 0..=60_000);
    let settings = stream
        .zip(clock_utc)
        .map(|(stream, clock_utc)| LabSettings {
            mode: raw.mode,
            stream,
            root,
            egress: raw.egress,
            clock_utc,
            terrain,
            ice,
            valley: raw.valley,
            edge: raw.edge,
            link: raw.link,
        });
    check.finish(settings)
}

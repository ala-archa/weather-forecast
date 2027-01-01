use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use url::Url;

use super::check::Check;
use super::valley::MIN_LINK_BPS;
use super::{Algorithm, EdgeSettings, LocalUrl, Problem, ProjectSettings, Terrain, ValleySettings};
use crate::domain::{Mode, StreamId, UtcSecond};

/// Addresses of the private link between the nodes of the stand.
pub const VALLEY_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
pub const EDGE_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 2);
/// Name of the edge node in its test certificate.
pub const EDGE_HOST: &str = "edge.test";

pub const SYNC_PORT: u16 = 9443;
const SYNC_URL: &str = "https://edge.test:9443/sync/v1";
const VALLEY_SAN: &str = "valley.test";
/// Label of the station in the measurements of the stand.
pub const STATION_INSTANCE: &str = "station.test:9100";
const PROMETHEUS_URL: &str = "http://127.0.0.1:9090";

/// Overrides of the isolated test stand.
#[derive(Debug, Clone)]
pub struct LabSettings {
    pub mode: Mode,
    pub stream: StreamId,
    /// As in the files of the nodes, to try a change of the stream on the stand.
    pub state_stream: StreamId,
    pub root: PathBuf,
    pub egress: Egress,
    pub clock_utc: UtcSecond,
    pub terrain: PathBuf,
    pub ice: PathBuf,
    pub valley: LabLimits,
    pub edge: LabLimits,
    pub link: LabLink,
    sync_url: Url,
    prometheus_url: LocalUrl,
}

impl LabSettings {
    pub fn valley_root(&self) -> PathBuf {
        self.root.join("valley")
    }

    pub fn edge_root(&self) -> PathBuf {
        self.root.join("edge")
    }

    pub fn pki_dir(&self) -> PathBuf {
        self.root.join("pki")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Synthetic data that the nodes receive.
    pub fn inputs_dir(&self) -> PathBuf {
        self.root.join("inputs")
    }

    /// Synthetic runs of a model for the forecast.
    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }

    /// Real samples that check decoders and never reach a forecast.
    pub fn fixtures_dir(&self) -> PathBuf {
        self.root.join("fixtures")
    }

    pub fn clock_file(&self) -> PathBuf {
        self.root.join("clock.json")
    }

    /// Its presence breaks the link between the nodes.
    pub fn link_down_file(&self) -> PathBuf {
        self.root.join("link.down")
    }

    pub(super) fn apply_project(&self, project: &mut ProjectSettings) {
        project.area.terrain = Terrain::Cop30DemoRgi7;
        project.forecast.algorithm = Algorithm::SyntheticV1;
    }

    /// Every address and secret of the original file is replaced, none may be used here.
    pub(super) fn apply_valley(&self, valley: &mut ValleySettings) {
        valley.mode = self.mode;
        valley.stream = self.stream.clone();
        valley.state_stream = self.state_stream.clone();
        valley.root = self.valley_root();
        valley.threads = self.valley.threads;
        valley.memory_mib = self.valley.memory_mib;
        valley.network.earthdata_token_file = None;
        valley.sources.switch_off();
        let pki = self.pki_dir();
        valley.link.url = self.sync_url.clone();
        valley.link.client_cert = pki.join("valley.pem");
        valley.link.client_key = pki.join("valley.key");
        valley.link.ca = pki.join("test-ca.pem");
        valley.link.rate_bps = self.link.rate_bps;
    }

    /// Every address and secret of the original file is replaced, none may be used here.
    pub(super) fn apply_edge(&self, edge: &mut EdgeSettings) {
        edge.mode = self.mode;
        edge.stream = self.stream.clone();
        edge.state_stream = self.state_stream.clone();
        edge.root = self.edge_root();
        let pki = self.pki_dir();
        edge.sync.listen = SocketAddr::new(IpAddr::V4(EDGE_ADDRESS), SYNC_PORT);
        edge.sync.server_cert = pki.join("edge.pem");
        edge.sync.server_key = pki.join("edge.key");
        edge.sync.ca = pki.join("test-ca.pem");
        edge.sync.client_san = VALLEY_SAN.to_owned();
        // Only the address matters for isolation, the port stays as configured.
        edge.map.listen.set_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        edge.local.prometheus_url = self.prometheus_url.clone();
        edge.local.prometheus_instance = Some(STATION_INSTANCE.to_owned());
        edge.local.prometheus_job = None;
        edge.local.frames_enabled = false;
        edge.local.camera_url = None;
        edge.local.analyzer_url = None;
    }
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
    #[serde(default)]
    state_stream: Option<String>,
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
    let streams = check.streams(&raw.stream, raw.state_stream.as_deref());
    let root = check.root(&raw.root);
    let clock_utc = check.parsed("clock_utc", raw.clock_utc.parse());
    let terrain = check.path("terrain", &raw.terrain);
    let ice = check.path("ice", &raw.ice);
    check.range("valley.threads", raw.valley.threads, 1..=1024);
    check.range("valley.memory_mib", raw.valley.memory_mib, 512..=1_048_576);
    check.range("edge.threads", raw.edge.threads, 1..=1024);
    check.range("edge.memory_mib", raw.edge.memory_mib, 64..=1_048_576);
    check.range(
        "link.rate_bps",
        raw.link.rate_bps,
        MIN_LINK_BPS..=80_000_000,
    );
    check.range("link.rtt_ms", raw.link.rtt_ms, 0..=60_000);
    let urls = check
        .parsed("link", Url::parse(SYNC_URL))
        .zip(check.parsed("link", LocalUrl::parse(PROMETHEUS_URL)));
    let settings = streams.zip(clock_utc).zip(urls).map(
        |(((stream, state_stream), clock_utc), (sync_url, prometheus_url))| LabSettings {
            mode: raw.mode,
            stream,
            state_stream,
            root,
            egress: raw.egress,
            clock_utc,
            terrain,
            ice,
            valley: raw.valley,
            edge: raw.edge,
            link: raw.link,
            sync_url,
            prometheus_url,
        },
    );
    check.finish(settings)
}

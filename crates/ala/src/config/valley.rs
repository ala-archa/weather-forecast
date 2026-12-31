use std::path::{Path, PathBuf};

use serde::Deserialize;
use url::Url;

use super::Problem;
use super::check::{Check, has_credentials};
use crate::domain::{Mode, StreamId};
use crate::wire::BLOCK_BYTES;

/// A block has to pass in the 30 s that the node waits for it.
pub(super) const MIN_LINK_BPS: u32 = 80_000;

#[derive(Debug, Clone)]
pub struct ValleySettings {
    pub mode: Mode,
    pub stream: StreamId,
    pub root: PathBuf,
    pub threads: u32,
    pub memory_mib: u32,
    pub terrain: ValleyTerrain,
    pub network: ValleyNetwork,
    pub link: ValleyLink,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValleyTerrain {
    /// Checked files with the heights, the geoid and the outlines of the glaciers.
    pub geodata_dir: PathBuf,
    /// A cell where a smaller share is known takes its height from the other surface.
    pub min_valid_pct: u8,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValleyNetwork {
    pub all_mbit_s: u32,
    pub nwp_mbit_s: u32,
    pub quota_bytes_24h: u64,
    pub nwp_bytes_24h: u64,
    /// Not needed once the terrain is prepared.
    pub earthdata_token_file: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ValleyLink {
    pub url: Url,
    pub client_cert: PathBuf,
    pub client_key: PathBuf,
    pub ca: PathBuf,
    pub rate_bps: u32,
    pub poll_seconds: u32,
    pub block_bytes: u32,
    pub timeout_s: u32,
    pub max_backoff_s: u32,
    pub upload_frames: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Raw {
    version: u32,
    mode: Mode,
    stream: String,
    root: PathBuf,
    threads: u32,
    memory_mib: u32,
    terrain: ValleyTerrain,
    network: ValleyNetwork,
    link: RawLink,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLink {
    url: String,
    client_cert: PathBuf,
    client_key: PathBuf,
    ca: PathBuf,
    rate_bps: u32,
    poll_seconds: u32,
    block_bytes: u32,
    timeout_s: u32,
    max_backoff_s: u32,
    upload_frames: bool,
}

pub(super) fn check(file: &Path, raw: Raw) -> Result<ValleySettings, Vec<Problem>> {
    let mut check = Check::new(file);
    check.version(raw.version);
    check.node_mode(raw.mode);
    let stream = check.stream(&raw.stream);
    let root = check.root(&raw.root);
    check.range("threads", raw.threads, 1..=1024);
    check.range("memory_mib", raw.memory_mib, 512..=1_048_576);
    let terrain = ValleyTerrain {
        geodata_dir: check.path("terrain.geodata_dir", &raw.terrain.geodata_dir),
        min_valid_pct: raw.terrain.min_valid_pct,
    };
    check.range("terrain.min_valid_pct", terrain.min_valid_pct, 1..=100);
    check_network(&mut check, &raw.network);
    let link = check_link(&mut check, raw.link, raw.mode);
    let settings = stream.zip(link).map(|(stream, link)| ValleySettings {
        mode: raw.mode,
        stream,
        root,
        threads: raw.threads,
        memory_mib: raw.memory_mib,
        terrain,
        network: raw.network,
        link,
    });
    check.finish(settings)
}

fn check_network(check: &mut Check<'_>, network: &ValleyNetwork) {
    check.range("network.all_mbit_s", network.all_mbit_s, 1..=80);
    check.range("network.nwp_mbit_s", network.nwp_mbit_s, 1..=80);
    check.ensure(
        network.nwp_mbit_s <= network.all_mbit_s,
        "network.nwp_mbit_s",
        "must not exceed all_mbit_s",
    );
    check.range(
        "network.quota_bytes_24h",
        network.quota_bytes_24h,
        1..=50_000_000_000,
    );
    check.range(
        "network.nwp_bytes_24h",
        network.nwp_bytes_24h,
        1..=42_000_000_000,
    );
    check.ensure(
        network.nwp_bytes_24h <= network.quota_bytes_24h,
        "network.nwp_bytes_24h",
        "must not exceed quota_bytes_24h",
    );
    if let Some(token) = &network.earthdata_token_file {
        check.absolute("network.earthdata_token_file", token);
    }
}

fn check_link(check: &mut Check<'_>, raw: RawLink, mode: Mode) -> Option<ValleyLink> {
    let url = check.parsed("link.url", Url::parse(&raw.url));
    if let Some(url) = &url {
        check.ensure(url.scheme() == "https", "link.url", "must use https");
        check.ensure(
            url.path() == "/sync/v1",
            "link.url",
            "path must be /sync/v1",
        );
        check.ensure(
            !has_credentials(url) && url.query().is_none() && url.fragment().is_none(),
            "link.url",
            "must not have credentials, query or fragment",
        );
        if let (Mode::Operational, Some(host)) = (mode, url.host()) {
            check.production_host("link.url", &host);
        }
    }
    check.absolute("link.client_cert", &raw.client_cert);
    check.absolute("link.client_key", &raw.client_key);
    check.absolute("link.ca", &raw.ca);
    check.range("link.rate_bps", raw.rate_bps, MIN_LINK_BPS..=80_000_000);
    check.range("link.poll_seconds", raw.poll_seconds, 1..=3600);
    check.equal("link.block_bytes", raw.block_bytes, BLOCK_BYTES);
    check.range("link.timeout_s", raw.timeout_s, 1..=300);
    check.range("link.max_backoff_s", raw.max_backoff_s, 2..=3600);
    Some(ValleyLink {
        url: url?,
        client_cert: raw.client_cert,
        client_key: raw.client_key,
        ca: raw.ca,
        rate_bps: raw.rate_bps,
        poll_seconds: raw.poll_seconds,
        block_bytes: raw.block_bytes,
        timeout_s: raw.timeout_s,
        max_backoff_s: raw.max_backoff_s,
        upload_frames: raw.upload_frames,
    })
}

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use url::Url;

use super::Problem;
use super::check::{Check, has_credentials, is_public_name};
use crate::domain::{Mode, Sha256Digest, StreamId};
use crate::wire::BLOCK_BYTES;

/// A block has to pass in the 30 s that the node waits for it.
pub(super) const MIN_LINK_BPS: u32 = 80_000;
/// Between the two speeds of the wind over the relief.
const MIN_MIXING_MS: f64 = 1.0;
/// Every one may cost several minutes before the next one is asked.
const MAX_MIRRORS: usize = 5;
/// Each one is asked by itself every time, and the node is not ours.
const MAX_STATIONS: usize = 10;
/// Of the geoid above the ellipsoid anywhere on the Earth, in metres, with some reserve:
/// EGM2008 has -107 to 86.
const UNDULATIONS_M: RangeInclusive<f64> = -110.0..=90.0;

#[derive(Debug, Clone)]
pub struct ValleySettings {
    pub mode: Mode,
    pub stream: StreamId,
    /// Whose the state directory is, see [`super::NodeSettings::state_stream`].
    pub state_stream: StreamId,
    pub root: PathBuf,
    /// Appears once the clock is set after a start of the machine, see `TrustedClock`.
    pub clock_synced_file: Option<PathBuf>,
    pub threads: u32,
    pub memory_mib: u32,
    pub terrain: ValleyTerrain,
    pub network: ValleyNetwork,
    pub sources: ValleySources,
    pub link: ValleyLink,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValleyTerrain {
    /// Checked files with the heights, the geoid and the outlines of the glaciers.
    pub geodata_dir: PathBuf,
    /// A cell where a smaller share is known takes its height from the other surface.
    pub min_valid_pct: u8,
    /// Without it the originals are those of the first area.
    #[serde(default)]
    pub originals: Option<Originals>,
    /// Without it the wind knows the height of a cell, but not the shape of the ground.
    #[serde(default)]
    pub wind: Option<ReliefWind>,
}

/// What is known of the files of another area before they are read.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Originals {
    /// Of `cop_all.tif`.
    pub surface_sha256: Sha256Digest,
    /// Of `egm08_window.tif`.
    pub geoid_sha256: Sha256Digest,
    /// Of `rgi_all.geojson`.
    pub glaciers_sha256: Sha256Digest,
    /// Height of the geoid above the ellipsoid at the station, from anywhere but the file. It
    /// tells a wrong sign and a raster of something else.
    pub station_geoid_m: f64,
    /// The inventory has nothing around the area. Without these words an empty file is a
    /// mistake.
    #[serde(default)]
    pub no_glaciers: bool,
}

/// Library of the wind over the relief and where it meets the wind of the models.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReliefWind {
    pub file: PathBuf,
    /// Of the whole file.
    pub sha256: Sha256Digest,
    /// Where the wind of the models is taken, above the plain of the calculation.
    pub height_m: f64,
    /// Up to this speed there the library is not used.
    pub from_ms: f64,
    /// From this speed on it is used alone, in between both winds are mixed.
    pub full_ms: f64,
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

/// What the running server loads by itself, every source is switched on alone.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValleySources {
    pub gfs025: bool,
    pub icon13: bool,
    pub ifs025: bool,
    pub ifs_o1280: bool,
    pub gefs025: bool,
    /// Takes its control and its surface from `ifs025`.
    pub ifs_ens025: bool,
    pub aifs025: bool,
    /// The temperature on the map takes AIFS as the voice of IFS, nothing else does.
    #[serde(default)]
    pub aifs_temperature: bool,
    pub isoc: bool,
    pub isoc_poll_minutes: u32,
    pub wis2: bool,
    pub wis2_poll_minutes: u32,
    /// Names of the stations in the network, those of the first area without them.
    #[serde(default)]
    pub wis2_stations: Option<Vec<String>>,
    pub sentinel2: bool,
    pub sentinel2_poll_hours: u32,
    /// Without it the members of the ensembles are loaded without their wind. Nothing on
    /// the map needs it, only the chance of a gust in the journal of the hut.
    #[serde(default = "yes")]
    pub ensemble_wind: bool,
    /// GFS is cut to the area by NOMADS, and its whole fields are only the last resort.
    #[serde(default)]
    pub gfs_window: bool,
    /// IFS on its native grid is read from the files of Open-Meteo, its API is only the last
    /// resort.
    #[serde(default)]
    pub open_meteo_storage: bool,
    #[serde(default)]
    pub mirrors: Mirrors,
}

fn yes() -> bool {
    true
}

/// Addresses with the files of the providers, in the order of the attempts. Those that are
/// not named are the built-in ones.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mirrors {
    #[serde(default)]
    pub ecmwf: Option<Vec<String>>,
    #[serde(default)]
    pub gfs: Option<Vec<String>>,
    #[serde(default)]
    pub gefs: Option<Vec<String>>,
    #[serde(default)]
    pub dwd: Option<Vec<String>>,
}

impl ValleySources {
    /// The test stand has no way to any of them.
    pub(super) fn switch_off(&mut self) {
        for one in [
            &mut self.gfs025,
            &mut self.icon13,
            &mut self.ifs025,
            &mut self.ifs_o1280,
            &mut self.gefs025,
            &mut self.ifs_ens025,
            &mut self.aifs025,
            &mut self.aifs_temperature,
            &mut self.isoc,
            &mut self.wis2,
            &mut self.sentinel2,
            &mut self.gfs_window,
            &mut self.open_meteo_storage,
        ] {
            *one = false;
        }
        self.mirrors = Mirrors::default();
    }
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
    #[serde(default)]
    state_stream: Option<String>,
    root: PathBuf,
    #[serde(default)]
    clock_synced_file: Option<PathBuf>,
    threads: u32,
    memory_mib: u32,
    terrain: ValleyTerrain,
    network: ValleyNetwork,
    sources: ValleySources,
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
    let streams = check.streams(&raw.stream, raw.state_stream.as_deref());
    let root = check.root(&raw.root);
    check.clock_synced_file(raw.clock_synced_file.as_deref(), raw.mode);
    check.range("threads", raw.threads, 1..=1024);
    check.range("memory_mib", raw.memory_mib, 512..=1_048_576);
    let terrain = ValleyTerrain {
        geodata_dir: check.path("terrain.geodata_dir", &raw.terrain.geodata_dir),
        min_valid_pct: raw.terrain.min_valid_pct,
        originals: raw.terrain.originals,
        wind: raw.terrain.wind.map(|wind| check_wind(&mut check, wind)),
    };
    check.range("terrain.min_valid_pct", terrain.min_valid_pct, 1..=100);
    if let Some(originals) = &terrain.originals {
        check.range(
            "terrain.originals.station_geoid_m",
            originals.station_geoid_m,
            UNDULATIONS_M,
        );
    }
    check_network(&mut check, &raw.network);
    check_sources(&mut check, &raw.sources);
    let link = check_link(&mut check, raw.link, raw.mode);
    let settings = streams
        .zip(link)
        .map(|((stream, state_stream), link)| ValleySettings {
            mode: raw.mode,
            stream,
            state_stream,
            root,
            clock_synced_file: raw.clock_synced_file,
            threads: raw.threads,
            memory_mib: raw.memory_mib,
            terrain,
            network: raw.network,
            sources: raw.sources,
            link,
        });
    check.finish(settings)
}

fn check_wind(check: &mut Check<'_>, wind: ReliefWind) -> ReliefWind {
    check.range("terrain.wind.height_m", wind.height_m, 500.0..=1500.0);
    check.range("terrain.wind.from_ms", wind.from_ms, 0.0..=10.0);
    check.range("terrain.wind.full_ms", wind.full_ms, 0.0..=20.0);
    // Without a distance between them the wind would jump.
    check.ensure(
        wind.full_ms - wind.from_ms >= MIN_MIXING_MS,
        "terrain.wind.full_ms",
        format_args!("must be at least {MIN_MIXING_MS} above from_ms"),
    );
    ReliefWind {
        file: check.path("terrain.wind.file", &wind.file),
        ..wind
    }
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

fn check_sources(check: &mut Check<'_>, sources: &ValleySources) {
    check.ensure(
        sources.ifs025 || !sources.ifs_ens025,
        "sources.ifs_ens025",
        "needs ifs025",
    );
    check.ensure(
        sources.aifs025 || !sources.aifs_temperature,
        "sources.aifs_temperature",
        "needs aifs025",
    );
    // More often than the starting values of the specification is more than the owners of
    // the networks have been asked for.
    let day = 24 * 60;
    check.range(
        "sources.isoc_poll_minutes",
        sources.isoc_poll_minutes,
        10..=day,
    );
    check.range(
        "sources.wis2_poll_minutes",
        sources.wis2_poll_minutes,
        10..=day,
    );
    check.range(
        "sources.sentinel2_poll_hours",
        sources.sentinel2_poll_hours,
        1..=24,
    );
    if let Some(stations) = &sources.wis2_stations {
        check_stations(check, stations);
    }
    let Mirrors {
        ecmwf,
        gfs,
        gefs,
        dwd,
    } = &sources.mirrors;
    for (name, mirrors) in [("ecmwf", ecmwf), ("gfs", gfs), ("gefs", gefs), ("dwd", dwd)] {
        if let Some(mirrors) = mirrors {
            check_mirrors(check, &format!("sources.mirrors.{name}"), mirrors);
        }
    }
}

fn check_stations(check: &mut Check<'_>, stations: &[String]) {
    let field = "sources.wis2_stations";
    check.range(field, stations.len(), 1..=MAX_STATIONS);
    for (number, station) in stations.iter().enumerate() {
        let field = format!("{field}[{number}]");
        check.ensure(
            is_wigos_name(station),
            &field,
            "is not a WIGOS identifier like 0-417-0-38486",
        );
        let before = stations.iter().take(number);
        check.ensure(
            !before.into_iter().any(|one| one == station),
            &field,
            "is repeated",
        );
    }
}

/// The series, the issuer, the issue and the local name, as the manual of WIGOS has them.
fn is_wigos_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('-').collect();
    let [series, issuer, issue, local] = parts.as_slice() else {
        return false;
    };
    let is_number =
        |text: &str| text.bytes().all(|byte| byte.is_ascii_digit()) && text.parse::<u16>().is_ok();
    *series == "0"
        && is_number(issuer)
        && is_number(issue)
        && (1..=16).contains(&local.len())
        && local.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Only what the download of a public file needs: no secrets and no machine nearby.
fn check_mirrors(check: &mut Check<'_>, field: &str, mirrors: &[String]) {
    check.range(field, mirrors.len(), 1..=MAX_MIRRORS);
    let mut seen = Vec::new();
    for (number, mirror) in mirrors.iter().enumerate() {
        let field = format!("{field}[{number}]");
        let Some(url) = check.parsed(&field, Url::parse(mirror)) else {
            continue;
        };
        check.ensure(url.scheme() == "https", &field, "must use https");
        check.ensure(
            is_public_name(&url),
            &field,
            "must have the public name of a host and not an address",
        );
        check.ensure(url.port().is_none(), &field, "must not have a port");
        check.ensure(
            !has_credentials(&url) && url.query().is_none() && url.fragment().is_none(),
            &field,
            "must not have credentials, query or fragment",
        );
        // Otherwise the last part of the path would be lost.
        check.ensure(url.path().ends_with('/'), &field, "must end with /");
        check.ensure(!seen.contains(&url), &field, "is repeated");
        seen.push(url);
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

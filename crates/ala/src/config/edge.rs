use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use url::{Host, Url};

use super::Problem;
use super::check::{Check, is_host_name, listeners_collide};
use super::window_eval::check_limits;
use crate::core::EventLimits;
use crate::domain::{Mode, StreamId};

#[derive(Debug, Clone)]
pub struct EdgeSettings {
    pub mode: Mode,
    pub stream: StreamId,
    /// Whose the state directory is, see [`super::NodeSettings::state_stream`].
    pub state_stream: StreamId,
    pub root: PathBuf,
    /// Appears once the clock is set after a start of the machine, see `TrustedClock`.
    pub clock_synced_file: Option<PathBuf>,
    pub sync: EdgeSync,
    pub map: EdgeMap,
    pub local: EdgeLocal,
}

/// Private listener used by the valley server.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeSync {
    pub listen: SocketAddr,
    pub server_cert: PathBuf,
    pub server_key: PathBuf,
    pub ca: PathBuf,
    pub client_san: String,
}

/// Public read-only listener.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeMap {
    pub listen: SocketAddr,
    pub active_previous_count: u32,
    pub cache_mib: u32,
    pub min_free_mib: u32,
    /// Directory with the background of another area, without it there is the built-in one.
    #[serde(default)]
    pub basemap_dir: Option<PathBuf>,
    /// Whether the page has the tab with the weather of an outing.
    #[serde(default)]
    pub departures: bool,
    #[serde(default)]
    pub departure_marks: DepartureMarks,
}

/// From these values on the tab marks a number. They belong to the page alone, the experiment
/// of the valley has limits of its own.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DepartureMarks {
    pub min_gust_ms: f64,
    pub max_cold_c: f64,
    pub min_water_mm: f64,
}

impl Default for DepartureMarks {
    fn default() -> Self {
        Self {
            min_gust_ms: 15.0,
            max_cold_c: -20.0,
            min_water_mm: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EdgeLocal {
    pub prometheus_url: LocalUrl,
    /// Labels of the station, without them any station is taken as long as it is one.
    pub prometheus_instance: Option<String>,
    pub prometheus_job: Option<String>,
    pub poll_s: u32,
    pub journal_days: u32,
    pub frames_enabled: bool,
    /// Whether the map shows the last frame to everybody who can open it.
    pub frames_public: bool,
    /// Description of the last frame on the server that already takes them, not the camera.
    pub camera_url: Option<LocalUrl>,
    pub analyzer_url: Option<LocalUrl>,
    pub frame_ttl_h: u32,
}

/// Address of a local device. It may hold credentials, so it is never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalUrl(Url);

impl LocalUrl {
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        match Url::parse(text) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(Self(url)),
            Ok(_) => Err("must use http or https"),
            Err(_) => Err("is not a valid URL"),
        }
    }

    pub fn expose(&self) -> &Url {
        &self.0
    }
}

impl fmt::Debug for LocalUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalUrl(<hidden>)")
    }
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
    sync: EdgeSync,
    map: EdgeMap,
    local: RawLocal,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLocal {
    prometheus_url: String,
    #[serde(default)]
    prometheus_instance: Option<String>,
    #[serde(default)]
    prometheus_job: Option<String>,
    poll_s: u32,
    journal_days: u32,
    frames_enabled: bool,
    #[serde(default)]
    frames_public: bool,
    camera_url: Option<String>,
    analyzer_url: Option<String>,
    frame_ttl_h: u32,
}

pub(super) fn check(file: &Path, raw: Raw) -> Result<EdgeSettings, Vec<Problem>> {
    let mut check = Check::new(file);
    check.version(raw.version);
    check.node_mode(raw.mode);
    let streams = check.streams(&raw.stream, raw.state_stream.as_deref());
    let root = check.root(&raw.root);
    check.clock_synced_file(raw.clock_synced_file.as_deref(), raw.mode);
    check_sync(&mut check, &raw.sync, raw.mode);
    check_map(&mut check, &raw.map);
    check.ensure(
        !listeners_collide(raw.sync.listen, raw.map.listen),
        "map.listen",
        "must differ from sync.listen",
    );
    let local = check_local(&mut check, &raw.local);
    let settings = streams
        .zip(local)
        .map(|((stream, state_stream), local)| EdgeSettings {
            mode: raw.mode,
            stream,
            state_stream,
            root,
            clock_synced_file: raw.clock_synced_file,
            sync: raw.sync,
            map: raw.map,
            local,
        });
    check.finish(settings)
}

fn check_sync(check: &mut Check<'_>, sync: &EdgeSync, mode: Mode) {
    check.ensure(sync.listen.port() != 0, "sync.listen", "port must be set");
    check.absolute("sync.server_cert", &sync.server_cert);
    check.absolute("sync.server_key", &sync.server_key);
    check.absolute("sync.ca", &sync.ca);
    check.ensure(
        is_host_name(&sync.client_san),
        "sync.client_san",
        "is not a DNS name",
    );
    if mode == Mode::Operational {
        check.ensure(
            !sync.listen.ip().is_loopback(),
            "sync.listen",
            "loopback address in operational mode",
        );
        check.ensure(
            !sync.listen.ip().is_unspecified(),
            "sync.listen",
            "must name one interface in operational mode",
        );
        check.production_host("sync.client_san", &Host::Domain(&sync.client_san));
    }
}

fn check_map(check: &mut Check<'_>, map: &EdgeMap) {
    check.ensure(map.listen.port() != 0, "map.listen", "port must be set");
    check.range(
        "map.active_previous_count",
        map.active_previous_count,
        2..=10,
    );
    check.range("map.cache_mib", map.cache_mib, 1..=1024);
    check.range("map.min_free_mib", map.min_free_mib, 512..=1_048_576);
    if let Some(dir) = &map.basemap_dir {
        check.absolute("map.basemap_dir", dir);
    }
    let DepartureMarks {
        min_gust_ms,
        max_cold_c,
        min_water_mm,
    } = map.departure_marks;
    let limits = EventLimits {
        min_gust_ms,
        max_cold_c,
        min_water_mm,
    };
    check_limits(check, "map.departure_marks", limits);
}

/// Asks for an address that the node can read already.
fn plain(check: &mut Check<'_>, field: &'static str, url: &Option<LocalUrl>) {
    check.ensure(
        url.as_ref().is_none_or(|LocalUrl(url)| {
            url.scheme() == "http" && url.username().is_empty() && url.password().is_none()
        }),
        field,
        "must use http without a password, others are not supported yet",
    );
}

fn check_local(check: &mut Check<'_>, raw: &RawLocal) -> Option<EdgeLocal> {
    let prometheus_url = check.parsed("local.prometheus_url", LocalUrl::parse(&raw.prometheus_url));
    plain(check, "local.prometheus_url", &prometheus_url);
    for (field, label) in [
        ("local.prometheus_instance", &raw.prometheus_instance),
        ("local.prometheus_job", &raw.prometheus_job),
    ] {
        let is_label = |label: &String| {
            (1..=200).contains(&label.len()) && !label.contains(|c: char| c.is_control())
        };
        check.ensure(
            label.as_ref().is_none_or(is_label),
            field,
            "must be 1 to 200 characters",
        );
    }
    let mut optional = |field, url: &Option<String>| {
        url.as_deref()
            .and_then(|url| check.parsed(field, LocalUrl::parse(url)))
    };
    let camera_url = optional("local.camera_url", &raw.camera_url);
    let analyzer_url = optional("local.analyzer_url", &raw.analyzer_url);
    check.ensure(
        !raw.frames_enabled || raw.camera_url.is_some(),
        "local.camera_url",
        "is required when frames_enabled is true",
    );
    check.ensure(
        raw.frames_enabled || !raw.frames_public,
        "local.frames_public",
        "needs frames_enabled",
    );
    if raw.frames_enabled {
        plain(check, "local.camera_url", &camera_url);
    }
    check.range("local.poll_s", raw.poll_s, 1..=900);
    check.range("local.journal_days", raw.journal_days, 1..=366);
    check.range("local.frame_ttl_h", raw.frame_ttl_h, 1..=6);
    Some(EdgeLocal {
        prometheus_url: prometheus_url?,
        prometheus_instance: raw.prometheus_instance.clone(),
        prometheus_job: raw.prometheus_job.clone(),
        poll_s: raw.poll_s,
        journal_days: raw.journal_days,
        frames_enabled: raw.frames_enabled,
        frames_public: raw.frames_public,
        camera_url,
        analyzer_url,
        frame_ttl_h: raw.frame_ttl_h,
    })
}

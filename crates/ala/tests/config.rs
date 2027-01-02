// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use ala::config::{
    ConfigError, DepartureMarks, EvalMode, NodeSettings, load_edge, load_edge_in_lab, load_lab,
    load_temp_eval, load_valley, load_valley_in_lab, load_window_eval,
};
use ala::domain::Mode;

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");

fn original(name: &str) -> PathBuf {
    Path::new(CONFIG).join(format!("weather-forecast-{name}.yaml"))
}

/// Writes a copy of a working file with every `from` replaced by its `to`.
fn altered(test: &str, name: &str, changes: &[(&str, &str)]) -> PathBuf {
    let mut text = fs::read_to_string(original(name)).unwrap();
    for (from, to) in changes {
        assert_eq!(text.matches(from).count(), 1, "{name}: {from:?}");
        text = text.replace(from, to);
    }
    write(test, name, text.as_bytes())
}

fn write(test: &str, name: &str, bytes: &[u8]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("weather-forecast-{name}.yaml"));
    fs::write(&file, bytes).unwrap();
    file
}

/// Loads the file as its own profile next to working files.
fn load(name: &str, file: &Path) -> Result<(), ConfigError> {
    match name {
        "project" => load_valley(file, &original("valley")).map(drop),
        "valley" => load_valley(&original("project"), file).map(drop),
        "edge" => load_edge(&original("project"), file).map(drop),
        "lab" => load_lab(&original("project"), file).map(drop),
        "temp-eval" => load_temp_eval(file).map(drop),
        "window-eval" => load_window_eval(file).map(drop),
        _ => panic!("unknown profile {name}"),
    }
}

/// Expects exactly one problem, in the given field and with the given reason.
fn assert_rejected(test: &str, name: &str, changes: &[(&str, &str)], field: &str, reason: &str) {
    let file = altered(test, name, changes);
    let problems = load(name, &file)
        .expect_err(&format!("{changes:?}"))
        .problems;
    assert_eq!(problems.len(), 1, "{changes:?}: {problems:?}");
    assert_eq!(problems[0].file, file);
    assert_eq!(
        problems[0].field.as_deref().unwrap_or(""),
        field,
        "{changes:?}: {problems:?}"
    );
    assert!(
        problems[0].reason.contains(reason),
        "{changes:?}: {problems:?}"
    );
}

#[test]
fn working_files_are_accepted() {
    let project = original("project");
    let valley = load_valley(&project, &original("valley")).unwrap();
    assert_eq!(valley.node.mode, Mode::Shadow);
    assert_eq!(valley.node.stream.as_str(), "area7-shadow-v1");
    // Written as an integer, read as a fraction.
    assert_eq!(valley.project.station.elevation_m, 3370.0);

    let edge = load_edge(&project, &original("edge")).unwrap();
    assert_eq!(edge.node.stream, valley.node.stream);
    assert!(edge.node.local.camera_url.is_none());
    assert_eq!(edge.project_digest, valley.project_digest);

    let lab = load_lab(&project, &original("lab")).unwrap();
    assert_eq!(lab.node.mode, Mode::Synthetic);
    assert_eq!(lab.node.clock_utc.to_string(), "2026-01-01T00:02:00Z");
    assert!(lab.node.terrain.is_file() && lab.node.ice.is_file());
    assert_eq!(lab.node.root, Path::new(CONFIG).join("../var/lab"));
}

#[test]
fn digest_is_the_hash_of_the_file() {
    let project = write("digest", "project", &fs::read(original("project")).unwrap());
    let loaded = load_valley(&project, &original("valley")).unwrap();
    let same = load_valley(&original("project"), &original("valley")).unwrap();
    assert_eq!(loaded.project_digest, same.project_digest);
    let commented = altered("digest", "valley", &[("version: 1\n", "version: 1 # x\n")]);
    let changed = load_valley(&original("project"), &commented).unwrap();
    assert_ne!(changed.node_digest, same.node_digest);
    assert_eq!(changed.node_digest.to_string().len(), 64);
}

#[test]
fn strict_yaml() {
    let cases: &[(&str, &str, &str, &str)] = &[
        // Duplicate and unknown keys, at the top and inside sections.
        (
            "valley",
            "threads: 20",
            "threads: 20\nthreads: 20",
            "duplicate",
        ),
        (
            "project",
            "  cols: 235",
            "  cols: 235\n  cols: 235",
            "duplicate",
        ),
        (
            "valley",
            "threads: 20",
            "threads: 20\nthread: 1",
            "unknown field",
        ),
        (
            "project",
            "  cols: 235",
            "  cols: 235\n  col: 1",
            "unknown field",
        ),
        (
            "edge",
            "  poll_s: 120",
            "  poll_s: 120\n  poll: 1",
            "unknown field",
        ),
        (
            "lab",
            "{threads: 2,",
            "{cores: 1, threads: 2,",
            "unknown field",
        ),
        ("valley", "threads: 20\n", "", "missing field"),
        // Wrong scalar types.
        ("project", "rows: 235", "rows: \"235\"", ""),
        ("project", "rows: 235", "rows: 235.0", ""),
        ("project", "rows: 235", "rows: -235", ""),
        ("project", "rows: 235", "rows: 99999999999", ""),
        ("project", "rows: 235", "rows: null", ""),
        ("project", "lat: 42.53494", "lat: \"42.53494\"", ""),
        ("project", "lat: 42.53494", "lat: .nan", ""),
        ("project", "lat: 42.53494", "lat: .inf", ""),
        ("project", "use_rh: false", "use_rh: no", ""),
        ("project", "use_rh: false", "use_rh: \"false\"", ""),
        ("project", "use_rh: false", "use_rh: 0", ""),
        ("valley", "stream: area7-shadow-v1", "stream: 12", ""),
        ("valley", "stream: area7-shadow-v1", "stream: true", ""),
        // Names outside of the closed lists.
        ("valley", "mode: shadow", "mode: production", "production"),
        ("valley", "mode: shadow", "mode: Shadow", "Shadow"),
        ("project", "[gfs, icon, ifs]", "[gfs, icon, aifs]", "aifs"),
        (
            "project",
            "cop30-rgi7",
            "cop30-demo-rgi7",
            "cop30-demo-rgi7",
        ),
        // Its heights are wrong here by up to 22 m.
        ("project", "cop30-rgi7", "hma8_mos_v1", "hma8_mos_v1"),
        ("lab", "egress: deny", "egress: allow", "allow"),
        // Features of YAML that are not needed here.
        ("valley", "threads: 20", "threads: &n 20", "anchor"),
        ("valley", "threads: 20", "threads: *n", ""),
        ("valley", "threads: 20", "threads: !custom 20", "tag"),
        ("project", "area:\n", "area:\n  <<: {cols: 235}\n", "merge"),
        (
            "valley",
            "upload_frames: false",
            "upload_frames: false\n---\nversion: 1",
            "document",
        ),
        (
            "valley",
            "root: /srv/weather-forecast",
            "root: ${HOME}\nx: ${HOME}",
            "unknown field",
        ),
        ("valley", "threads: 20", "threads: [20", ""),
    ];
    for (name, from, to, reason) in cases {
        assert_rejected("strict", name, &[(from, to)], "", reason);
    }
}

#[test]
fn shell_substitution_is_not_performed() {
    let file = altered(
        "shell",
        "valley",
        &[("root: /srv/weather-forecast", "root: /srv/${HOME}")],
    );
    let loaded = load_valley(&original("project"), &file).unwrap();
    assert_eq!(loaded.node.root, Path::new("/srv/${HOME}"));
}

#[test]
fn values_out_of_range() {
    let cases: &[(&str, &str, &str, &str, &str)] = &[
        (
            "project",
            "version: 1",
            "version: 2",
            "version",
            "must be 1",
        ),
        (
            "project",
            "Asia/Bishkek",
            "Europe/Zurich",
            "timezone",
            "clocks are never changed",
        ),
        ("project", "id: area7", "id: \"\"", "area.id", "empty"),
        (
            "project",
            "name: Ала-Арча",
            "name: \"\"",
            "area.name",
            "1 to 40",
        ),
        (
            "project",
            "name: Ала-Арча",
            "name: \" Ала-Арча\"",
            "area.name",
            "spaces",
        ),
        (
            "project",
            "name: Хижина Рацека",
            "name: \"{place}\"",
            "station.name",
            "braces",
        ),
        (
            "project",
            "name: Хижина Рацека",
            "name: Хижина под самой далёкой из северных вершин",
            "station.name",
            "1 to 40",
        ),
        (
            "edge",
            "basemap_dir: null",
            "basemap_dir: maps/here",
            "map.basemap_dir",
            "absolute",
        ),
        (
            "edge",
            "min_gust_ms: 15",
            "min_gust_ms: 4.9",
            "map.departure_marks.min_gust_ms",
            "outside of",
        ),
        (
            "edge",
            "max_cold_c: -20",
            "max_cold_c: 20",
            "map.departure_marks.max_cold_c",
            "outside of",
        ),
        (
            "edge",
            "min_water_mm: 1",
            "min_water_mm: 0",
            "map.departure_marks.min_water_mm",
            "outside of",
        ),
        (
            "project",
            "pixel_m: 30",
            "pixel_m: 90",
            "area.pixel_m",
            "must be 30",
        ),
        ("project", "EPSG:32643", "EPSG:4326", "", "must be"),
        ("project", "EPSG:32643", "EPSG:3857", "", "must be"),
        ("project", "EPSG:32643", "EPSG:32661", "", "must be"),
        ("project", "EPSG:32643", "EPSG:32743", "", "southern"),
        ("project", "EGM2008", "WGS84", "area.vertical", "must be"),
        ("project", "west: 459531", "west: 1", "area.west", "outside"),
        (
            "project",
            "north: 4710825",
            "north: 10000001",
            "area.north",
            "outside",
        ),
        (
            "project",
            "cols: 235",
            "cols: 167",
            "area.cols",
            "must be 235",
        ),
        (
            "project",
            "rows: 235",
            "rows: 167",
            "area.rows",
            "must be 235",
        ),
        (
            "project",
            "halo_cells: 167",
            "halo_cells: 1001",
            "area.halo_cells",
            "outside",
        ),
        ("project", "id: hut", "id: \"\"", "station.id", "empty"),
        (
            "project",
            "lat: 42.53494",
            "lat: 90.1",
            "station.lat",
            "outside",
        ),
        (
            "project",
            "lon: 74.528937",
            "lon: -180.1",
            "station.lon",
            "outside",
        ),
        (
            "project",
            "elevation_m: 3370",
            "elevation_m: 9001",
            "station.elevation_m",
            "outside",
        ),
        (
            "project",
            "issue_every_min: 60",
            "issue_every_min: 30",
            "clock.issue_every_min",
            "must be 60",
        ),
        (
            "project",
            "publish_hours: 72",
            "publish_hours: 48",
            "clock.publish_hours",
            "must be 72",
        ),
        (
            "project",
            "reserve_hours: 12",
            "reserve_hours: 13",
            "clock.reserve_hours",
            "outside",
        ),
        (
            "project",
            "fetch_lead_h: 96",
            "fetch_lead_h: 83",
            "clock.fetch_lead_h",
            "cover",
        ),
        (
            "project",
            "fetch_lead_h: 96",
            "fetch_lead_h: 385",
            "clock.fetch_lead_h",
            "outside",
        ),
        (
            "project",
            "aging_after_h: 3",
            "aging_after_h: 0",
            "clock.aging_after_h",
            "outside",
        ),
        (
            "project",
            "aging_after_h: 3",
            "aging_after_h: 6",
            "clock.stale_after_h",
            "greater",
        ),
        (
            "project",
            "stale_after_h: 6",
            "stale_after_h: 72",
            "clock.stale_after_h",
            "less",
        ),
        (
            "project",
            "clock_error_s: 120",
            "clock_error_s: 0",
            "clock.clock_error_s",
            "outside",
        ),
        (
            "project",
            "[gfs, icon, ifs]",
            "[]",
            "forecast.primary_families",
            "empty",
        ),
        (
            "project",
            "[gfs, icon, ifs]",
            "[gfs, gfs]",
            "forecast.primary_families",
            "repeated",
        ),
        (
            "project",
            "[ifs_ens025, gefs025]",
            "[gefs025, gefs025]",
            "forecast.ensembles",
            "repeated",
        ),
        (
            "project",
            "[aifs025]",
            "[aifs025, aifs025]",
            "forecast.shadow",
            "repeated",
        ),
        (
            "project",
            "threshold_wet_mm: 0.1",
            "threshold_wet_mm: 0",
            "forecast.threshold_wet_mm",
            "outside",
        ),
        (
            "project",
            "threshold_gust_ms: 15",
            "threshold_gust_ms: 101",
            "forecast.threshold_gust_ms",
            "outside",
        ),
        (
            "project",
            "max_init_age_h: 24",
            "max_init_age_h: 25",
            "forecast.max_init_age_h",
            "outside",
        ),
        (
            "project",
            "ensemble_min_fraction: 1.0",
            "ensemble_min_fraction: 0.9",
            "forecast.ensemble_min_fraction",
            "outside",
        ),
        (
            "project",
            "correction_temperature: false",
            "correction_temperature: true",
            "station.correction_temperature",
            "not implemented",
        ),
        (
            "project",
            "use_rh: false",
            "use_rh: true",
            "station.use_rh",
            "not implemented",
        ),
        (
            "project",
            "use_lux: false",
            "use_lux: true",
            "station.use_lux",
            "not implemented",
        ),
        (
            "project",
            "use_camera_features: false",
            "use_camera_features: true",
            "station.use_camera_features",
            "not implemented",
        ),
        (
            "project",
            "ice_correction: false",
            "ice_correction: true",
            "forecast.ice_correction",
            "not implemented",
        ),
        (
            "project",
            "deploy_learning: false",
            "deploy_learning: true",
            "forecast.deploy_learning",
            "not implemented",
        ),
        ("valley", "version: 1", "version: 0", "version", "must be 1"),
        (
            "valley",
            "mode: shadow",
            "mode: synthetic",
            "mode",
            "only in the lab",
        ),
        (
            "valley",
            "stream: area7-shadow-v1",
            "stream: a b",
            "stream",
            "80 characters",
        ),
        (
            "valley",
            "root: /srv/weather-forecast",
            "root: /srv/..",
            "root",
            "must not be /",
        ),
        (
            "valley",
            "root: /srv/weather-forecast",
            "root: \"\"",
            "root",
            "empty",
        ),
        ("valley", "threads: 20", "threads: 0", "threads", "outside"),
        (
            "valley",
            "memory_mib: 43008",
            "memory_mib: 511",
            "memory_mib",
            "outside",
        ),
        (
            "valley",
            "geodata_dir: /srv/weather-forecast-geodata",
            "geodata_dir: ''",
            "terrain.geodata_dir",
            "empty",
        ),
        (
            "valley",
            "isoc_poll_minutes: 30",
            "isoc_poll_minutes: 9",
            "sources.isoc_poll_minutes",
            "outside",
        ),
        (
            "valley",
            "wis2_poll_minutes: 10",
            "wis2_poll_minutes: 9",
            "sources.wis2_poll_minutes",
            "outside",
        ),
        (
            "valley",
            "sentinel2_poll_hours: 6",
            "sentinel2_poll_hours: 0",
            "sources.sentinel2_poll_hours",
            "outside",
        ),
        (
            "valley",
            "ifs_ens025: false",
            "ifs_ens025: true",
            "sources.ifs_ens025",
            "needs ifs025",
        ),
        (
            "valley",
            "aifs_temperature: false",
            "aifs_temperature: true",
            "sources.aifs_temperature",
            "needs aifs025",
        ),
        (
            "valley",
            "min_valid_pct: 80",
            "min_valid_pct: 0",
            "terrain.min_valid_pct",
            "outside",
        ),
        (
            "valley",
            "min_valid_pct: 80",
            "min_valid_pct: 101",
            "terrain.min_valid_pct",
            "outside",
        ),
        (
            "valley",
            "nwp_mbit_s: 32",
            "nwp_mbit_s: 41",
            "network.nwp_mbit_s",
            "exceed",
        ),
        (
            "valley",
            "all_mbit_s: 40",
            "all_mbit_s: 81",
            "network.all_mbit_s",
            "outside",
        ),
        (
            "valley",
            "nwp_mbit_s: 32",
            "nwp_mbit_s: 0",
            "network.nwp_mbit_s",
            "outside",
        ),
        (
            "valley",
            "quota_bytes_24h: 50000000000",
            "quota_bytes_24h: 50000000001",
            "network.quota_bytes_24h",
            "outside",
        ),
        (
            "valley",
            "quota_bytes_24h: 50000000000",
            "quota_bytes_24h: 41000000000",
            "network.nwp_bytes_24h",
            "exceed",
        ),
        (
            "valley",
            "nwp_bytes_24h: 42000000000",
            "nwp_bytes_24h: 42000000001",
            "network.nwp_bytes_24h",
            "outside",
        ),
        (
            "valley",
            "/run/credentials/weather-forecast/earthdata",
            "earthdata",
            "network.earthdata_token_file",
            "absolute",
        ),
        (
            "valley",
            "https://edge.test:9443/sync/v1",
            "nonsense",
            "link.url",
            "URL",
        ),
        (
            "valley",
            "https://edge.test",
            "http://edge.test",
            "link.url",
            "https",
        ),
        (
            "valley",
            ":9443/sync/v1",
            ":9443/sync/v1/",
            "link.url",
            "/sync/v1",
        ),
        (
            "valley",
            ":9443/sync/v1",
            ":9443/sync/v1?a=b",
            "link.url",
            "query",
        ),
        (
            "valley",
            ":9443/sync/v1",
            ":9443/sync/v1#a",
            "link.url",
            "fragment",
        ),
        (
            "valley",
            "https://edge.test",
            "https://u:p@edge.test",
            "link.url",
            "credentials",
        ),
        (
            "valley",
            "/run/credentials/weather-forecast/server.pem",
            "server.pem",
            "link.client_cert",
            "absolute",
        ),
        (
            "valley",
            "/run/credentials/weather-forecast/server.key",
            "server.key",
            "link.client_key",
            "absolute",
        ),
        (
            "valley",
            "/etc/weather-forecast/sync-ca.pem",
            "sync-ca.pem",
            "link.ca",
            "absolute",
        ),
        (
            "valley",
            "rate_bps: 800000",
            "rate_bps: 0",
            "link.rate_bps",
            "outside",
        ),
        (
            "valley",
            "poll_seconds: 120",
            "poll_seconds: 0",
            "link.poll_seconds",
            "outside",
        ),
        (
            "valley",
            "block_bytes: 262144",
            "block_bytes: 65536",
            "link.block_bytes",
            "must be 262144",
        ),
        (
            "valley",
            "timeout_s: 30",
            "timeout_s: 0",
            "link.timeout_s",
            "outside",
        ),
        (
            "valley",
            "max_backoff_s: 300",
            "max_backoff_s: 1",
            "link.max_backoff_s",
            "outside",
        ),
        ("edge", "version: 1", "version: 2", "version", "must be 1"),
        (
            "edge",
            "mode: shadow",
            "mode: synthetic",
            "mode",
            "only in the lab",
        ),
        (
            "edge",
            "stream: area7-shadow-v1",
            "stream: a/b",
            "stream",
            "80 characters",
        ),
        (
            "edge",
            "root: /var/lib/weather-forecast",
            "root: /",
            "root",
            "must not be /",
        ),
        (
            "edge",
            "127.0.0.1:9443",
            "127.0.0.1:0",
            "sync.listen",
            "port",
        ),
        (
            "edge",
            "127.0.0.1:9080",
            "127.0.0.1:0",
            "map.listen",
            "port",
        ),
        (
            "edge",
            "127.0.0.1:9080",
            "127.0.0.1:9443",
            "map.listen",
            "differ",
        ),
        (
            "edge",
            "127.0.0.1:9080",
            "0.0.0.0:9443",
            "map.listen",
            "differ",
        ),
        (
            "edge",
            "/run/credentials/weather-forecast/edge.pem",
            "edge.pem",
            "sync.server_cert",
            "absolute",
        ),
        (
            "edge",
            "/run/credentials/weather-forecast/edge.key",
            "edge.key",
            "sync.server_key",
            "absolute",
        ),
        (
            "edge",
            "/etc/weather-forecast/sync-ca.pem",
            "ca.pem",
            "sync.ca",
            "absolute",
        ),
        (
            "edge",
            "client_san: valley.test",
            "client_san: \"*.test\"",
            "sync.client_san",
            "DNS",
        ),
        (
            "edge",
            "active_previous_count: 2",
            "active_previous_count: 1",
            "map.active_previous_count",
            "outside",
        ),
        (
            "edge",
            "cache_mib: 64",
            "cache_mib: 0",
            "map.cache_mib",
            "outside",
        ),
        (
            "edge",
            "min_free_mib: 512",
            "min_free_mib: 511",
            "map.min_free_mib",
            "outside",
        ),
        (
            "edge",
            "http://127.0.0.1:9090",
            "nonsense",
            "local.prometheus_url",
            "URL",
        ),
        (
            "edge",
            "http://127.0.0.1:9090",
            "file:///etc",
            "local.prometheus_url",
            "http",
        ),
        (
            "edge",
            "http://127.0.0.1:9090",
            "https://127.0.0.1:9090",
            "local.prometheus_url",
            "http",
        ),
        (
            "edge",
            "http://127.0.0.1:9090",
            "http://user:word@127.0.0.1:9090",
            "local.prometheus_url",
            "password",
        ),
        (
            "edge",
            "prometheus_instance: null",
            "prometheus_instance: ''",
            "local.prometheus_instance",
            "characters",
        ),
        (
            "edge",
            "camera_url: null",
            "camera_url: ftp://cam",
            "local.camera_url",
            "http",
        ),
        (
            "edge",
            "analyzer_url: null",
            "analyzer_url: nonsense",
            "local.analyzer_url",
            "URL",
        ),
        (
            "edge",
            "frames_enabled: false",
            "frames_enabled: true",
            "local.camera_url",
            "required",
        ),
        (
            "edge",
            "frames_public: false",
            "frames_public: true",
            "local.frames_public",
            "needs frames_enabled",
        ),
        (
            "edge",
            "poll_s: 120",
            "poll_s: 901",
            "local.poll_s",
            "outside",
        ),
        (
            "edge",
            "journal_days: 30",
            "journal_days: 0",
            "local.journal_days",
            "outside",
        ),
        (
            "edge",
            "frame_ttl_h: 6",
            "frame_ttl_h: 7",
            "local.frame_ttl_h",
            "outside",
        ),
        ("lab", "version: 1", "version: 2", "version", "must be 1"),
        (
            "lab",
            "mode: synthetic",
            "mode: operational",
            "mode",
            "must be synthetic",
        ),
        (
            "lab",
            "stream: demo-area7-v1",
            "stream: \"\"",
            "stream",
            "80 characters",
        ),
        (
            "lab",
            "root: ../var/lab",
            "root: /",
            "root",
            "must not be /",
        ),
        ("lab", "00:02:00Z", "00:02:00+06:00", "clock_utc", "valid"),
        (
            "lab",
            "terrain: ../geo/data/area7_dem.f32le",
            "terrain: \"\"",
            "terrain",
            "empty",
        ),
        (
            "lab",
            "ice: ../geo/data/area7_glacier.u8",
            "ice: \"\"",
            "ice",
            "empty",
        ),
        (
            "lab",
            "threads: 10",
            "threads: 0",
            "valley.threads",
            "outside",
        ),
        (
            "lab",
            "memory_mib: 16384",
            "memory_mib: 1",
            "valley.memory_mib",
            "outside",
        ),
        (
            "lab",
            "threads: 2,",
            "threads: 0,",
            "edge.threads",
            "outside",
        ),
        (
            "lab",
            "memory_mib: 512",
            "memory_mib: 1",
            "edge.memory_mib",
            "outside",
        ),
        (
            "lab",
            "rate_bps: 800000",
            "rate_bps: 1",
            "link.rate_bps",
            "outside",
        ),
        (
            "lab",
            "rtt_ms: 300",
            "rtt_ms: 60001",
            "link.rtt_ms",
            "outside",
        ),
    ];
    for (name, from, to, field, reason) in cases {
        assert_rejected("range", name, &[(from, to)], field, reason);
    }
}

#[test]
fn operational_mode_rejects_sample_addresses() {
    let on = ("mode: shadow", "mode: operational");
    let test = "operational";
    let synced = (
        "clock_synced_file: null",
        "clock_synced_file: /run/weather-forecast-clock/synced",
    );

    let url = "https://edge.test:9443";
    for (host, reason) in [
        ("https://edge.test:9443", "test host"),
        ("https://localhost:9443", "test host"),
        ("https://127.0.0.1:9443", "loopback"),
        ("https://[::1]:9443", "loopback"),
    ] {
        assert_rejected(
            test,
            "valley",
            &[on, synced, (url, host)],
            "link.url",
            reason,
        );
    }
    let address = (url, "https://10.0.0.7:9443");
    let (field, needed) = ("clock_synced_file", "operational mode");
    assert_rejected(test, "valley", &[on, address], field, needed);
    let relative = (synced.0, "clock_synced_file: synced");
    assert_rejected(test, "edge", &[relative], field, "absolute");
    let valley = altered(test, "valley", &[on, address, synced]);
    assert_eq!(load("valley", &valley), Ok(()));

    let listen = ("127.0.0.1:9443", "10.0.0.7:9443");
    let san = ("valley.test", "valley.ala.kg");
    assert_rejected(test, "edge", &[on, san, listen], field, needed);
    assert_rejected(test, "edge", &[on, synced, san], "sync.listen", "loopback");
    assert_rejected(
        test,
        "edge",
        &[on, synced, listen],
        "sync.client_san",
        "test host",
    );
    let any = ("127.0.0.1:9443", "0.0.0.0:9443");
    assert_rejected(
        test,
        "edge",
        &[on, synced, san, any],
        "sync.listen",
        "one interface",
    );
    let edge = altered(test, "edge", &[on, synced, san, listen]);
    assert_eq!(load("edge", &edge), Ok(()));
}

/// A new stream in an old directory: only its releases move.
#[test]
fn releases_of_a_later_stream_have_their_own_place() {
    let plain = load_valley(&original("project"), &original("valley")).unwrap();
    assert_eq!(plain.node.state_stream, plain.node.stream);
    assert_eq!(
        plain.node.channel_root(),
        Path::new("/srv/weather-forecast")
    );
    assert_eq!(plain.node.streams(), [&plain.node.stream]);

    let later = "stream: area7-shadow-v1\nstate_stream: hut-trial-1";
    let stream = [("stream: area7-shadow-v1", later)];
    let valley = altered("later", "valley", &stream);
    let valley = load_valley(&original("project"), &valley).unwrap().node;
    assert_eq!(valley.state_stream.as_str(), "hut-trial-1");
    assert_eq!(valley.root, Path::new("/srv/weather-forecast"));
    let place = Path::new("/srv/weather-forecast/channels/area7-shadow-v1");
    assert_eq!(valley.channel_root(), place);
    assert_eq!(valley.streams(), [&valley.stream, &valley.state_stream]);
    let edge = altered("later", "edge", &stream);
    let edge = load_edge(&original("project"), &edge).unwrap().node;
    assert_eq!(edge.state_stream.as_str(), "hut-trial-1");
    let place = Path::new("/var/lib/weather-forecast/channels/area7-shadow-v1");
    assert_eq!(edge.channel_root(), place);

    // The same name twice means the same as once.
    let same = "stream: area7-shadow-v1\nstate_stream: area7-shadow-v1";
    let same = altered("later", "edge", &[("stream: area7-shadow-v1", same)]);
    let same = load_edge(&original("project"), &same).unwrap().node;
    assert_eq!(same.channel_root(), Path::new("/var/lib/weather-forecast"));

    for (to, field, reason) in [
        (
            "stream: ..\nstate_stream: hut-trial-1",
            "stream",
            "begin with a dot",
        ),
        (
            "stream: a\nstate_stream: a/b",
            "state_stream",
            "80 characters",
        ),
        (
            "stream: a\nstate_stream: \"\"",
            "state_stream",
            "80 characters",
        ),
    ] {
        for name in ["edge", "valley"] {
            let change = [("stream: area7-shadow-v1", to)];
            assert_rejected("later", name, &change, field, reason);
        }
    }
}

#[test]
fn all_problems_are_reported_at_once() {
    let project = altered(
        "all",
        "project",
        &[
            ("rows: 235", "rows: 1"),
            ("reserve_hours: 12", "reserve_hours: 99"),
        ],
    );
    let valley = altered("all", "valley", &[("threads: 20", "threads: 0")]);
    let error = load_valley(&project, &valley).unwrap_err();
    let fields: Vec<_> = error
        .problems
        .iter()
        .filter_map(|problem| problem.field.as_deref())
        .collect();
    assert_eq!(
        fields,
        [
            "area.rows",
            "clock.reserve_hours",
            "clock.fetch_lead_h",
            "threads"
        ]
    );
    assert_eq!(error.to_string().lines().count(), 4);
}

#[test]
fn unusable_files() {
    let missing = Path::new(CONFIG).join("no-such-file.yaml");
    assert!(load("valley", &missing).is_err());
    assert!(load("valley", Path::new(CONFIG)).is_err());

    let mut large = fs::read(original("valley")).unwrap();
    large.push(b'#');
    large.resize(64 * 1024, b'x');
    assert_eq!(load("valley", &write("files", "valley", &large)), Ok(()));
    large.push(b'x');
    let error = load("valley", &write("files", "valley", &large)).unwrap_err();
    assert!(error.to_string().contains("larger"), "{error}");

    for bytes in [&b""[..], b"# only a comment\n", b"version: \xff\n"] {
        assert!(load("valley", &write("files", "valley", bytes)).is_err());
    }
}

#[test]
fn camera_credentials_are_never_printed() {
    let secret = "hunter2";
    let good = format!("camera_url: http://user:{secret}@10.0.0.9/snapshot");
    let file = altered("secret", "edge", &[("camera_url: null", &good)]);
    let loaded = load_edge(&original("project"), &file).unwrap();
    assert!(!format!("{loaded:?}").contains(secret));
    let camera = loaded.node.local.camera_url.unwrap();
    assert_eq!(camera.expose().password(), Some(secret));

    for bad in [
        format!("camera_url: ftp://user:{secret}@10.0.0.9/"),
        format!("camera_url: http://user:{secret}@:bad/"),
        format!("{good}\n  {good}"),
        format!("{good}\n  camera: http://user:{secret}@10.0.0.9/"),
        format!("camera_url: [\"http://user:{secret}@10.0.0.9/\"]"),
        format!("frame_url: http://user:{secret}@10.0.0.9/"),
    ] {
        let file = altered("secret", "edge", &[("camera_url: null", &bad)]);
        let error = load_edge(&original("project"), &file).unwrap_err();
        assert!(!format!("{error} {error:?}").contains(secret), "{error}");
    }
}

#[test]
fn lab_profile_replaces_every_address_and_secret() {
    let (project, lab) = (original("project"), original("lab"));
    let root = Path::new(CONFIG).join("../var/lab");

    let plain = load_valley(&project, &original("valley")).unwrap();
    let valley = load_valley_in_lab(&project, &original("valley"), &lab).unwrap();
    assert_eq!(valley.node.mode, Mode::Synthetic);
    assert_eq!(valley.node.stream.as_str(), "demo-area7-v1");
    assert_eq!(valley.node.root, root.join("valley"));
    assert_eq!((valley.node.threads, valley.node.memory_mib), (10, 16384));
    assert_eq!(
        valley.node.link.url.as_str(),
        "https://edge.test:9443/sync/v1"
    );
    assert_eq!(valley.node.link.client_key, root.join("pki/valley.key"));
    assert_eq!(valley.node.network.earthdata_token_file, None);
    let text = format!("{:?}", valley.node);
    assert!(!text.contains("/run/") && !text.contains("/etc/"), "{text}");
    // Everything else stays as it was written.
    assert_eq!(valley.node.link.poll_seconds, plain.node.link.poll_seconds);
    assert_eq!(valley.node_digest, plain.node_digest);

    let edge = load_edge_in_lab(&project, &original("edge"), &lab).unwrap();
    assert_eq!(edge.node.mode, Mode::Synthetic);
    assert_eq!(edge.node.root, root.join("edge"));
    assert_eq!(edge.node.sync.listen.to_string(), "10.77.0.2:9443");
    assert!(edge.node.map.listen.ip().is_loopback());
    let text = format!("{:?}", edge.node);
    assert!(!text.contains("/run/") && !text.contains("/etc/"), "{text}");

    let context = valley.snapshot_context();
    assert_eq!(context.terrain, "cop30-demo-rgi7");
    assert_eq!(context.algorithm, "synthetic-v1");
    assert!(context.lab_sha256.is_some());
    assert_eq!(plain.snapshot_context().lab_sha256, None);
}

/// Nobody has agreed yet to be asked, and the stand has no way out at all.
#[test]
fn sources_are_off_until_they_are_switched_on() {
    const SOURCES: [&str; 10] = [
        "gfs025",
        "icon13",
        "ifs025",
        "ifs_o1280",
        "gefs025",
        "ifs_ens025",
        "aifs025",
        "isoc",
        "wis2",
        "sentinel2",
    ];
    let count = |text: &str| text.matches(": true").count();
    let (project, lab) = (original("project"), original("lab"));
    let plain = load_valley(&project, &original("valley")).unwrap();
    let plain = format!("{:?}", plain.node.sources);
    // The wind of the ensembles is loaded with them, the other ways of loading are off.
    assert!(plain.contains("ensemble_wind: true") && plain.contains("gfs_window: false"));
    assert_eq!((count(&plain), plain.matches(": false").count()), (1, 13));

    let lines = SOURCES.map(|name| [format!("  {name}: false"), format!("  {name}: true")]);
    let changes: Vec<(&str, &str)> = lines.iter().map(|[from, to]| (&**from, &**to)).collect();
    let file = altered("sources", "valley", &changes);
    let on = load_valley(&project, &file).unwrap();
    assert_eq!(count(&format!("{:?}", on.node.sources)), 11);
    let stand = load_valley_in_lab(&project, &file, &lab).unwrap();
    assert_eq!(count(&format!("{:?}", stand.node.sources)), 1);
}

#[test]
fn temperature_of_aifs_is_off_until_it_is_asked_for() {
    let (project, lab) = (original("project"), original("lab"));
    let both = "  aifs025: false\n  aifs_temperature: false\n";
    let load = |name: &str, text: &str| altered(name, "valley", &[(both, text)]);
    // A file of an earlier version does not know the key.
    let file = load("aifs-old", "  aifs025: true\n");
    let sources = load_valley(&project, &file).unwrap().node.sources;
    assert!(sources.aifs025 && !sources.aifs_temperature);
    let file = load("aifs-on", "  aifs025: true\n  aifs_temperature: true\n");
    assert!(
        load_valley(&project, &file)
            .unwrap()
            .node
            .sources
            .aifs_temperature
    );
    let sources = load_valley_in_lab(&project, &file, &lab).unwrap();
    assert!(!sources.node.sources.aifs_temperature);
}

/// A file of an earlier version has none of these keys and works as before.
#[test]
fn ways_of_loading_may_be_left_out_of_the_settings() {
    let keys = "  ensemble_wind: true\n  gfs_window: false\n  open_meteo_storage: false\n";
    let file = altered("ways-old", "valley", &[(keys, "")]);
    let sources = load_valley(&original("project"), &file)
        .unwrap()
        .node
        .sources;
    assert!(sources.ensemble_wind && !sources.gfs_window && !sources.open_meteo_storage);
    let mirrors = format!("{:?}", sources.mirrors);
    assert_eq!(mirrors.matches("None").count(), 4, "{mirrors}");

    let other = "  ensemble_wind: false\n  gfs_window: true\n  open_meteo_storage: true\n";
    let file = altered("ways-new", "valley", &[(keys, other)]);
    let sources = load_valley(&original("project"), &file)
        .unwrap()
        .node
        .sources;
    assert!(!sources.ensemble_wind && sources.gfs_window && sources.open_meteo_storage);
    // The stand has no way out, and the addresses are not for it either.
    let named = format!("{other}  mirrors: {{dwd: [\"https://example.org/\"]}}\n");
    let file = altered("ways-lab", "valley", &[(keys, &named)]);
    let lab = load_valley_in_lab(&original("project"), &file, &original("lab")).unwrap();
    let sources = lab.node.sources;
    assert!(!sources.gfs_window && !sources.open_meteo_storage);
    assert!(sources.mirrors.dwd.is_none());
}

#[test]
fn mirrors_are_public_addresses_of_files() {
    let key = "  gfs_window: false\n";
    let section = |mirrors: &str| format!("{key}  mirrors:\n    ecmwf: {mirrors}\n");
    let named = section("[\"https://one.example.org/a/\", \"https://two.example.org/\"]");
    let file = altered("mirrors", "valley", &[(key, &named)]);
    let sources = load_valley(&original("project"), &file)
        .unwrap()
        .node
        .sources;
    let expected = ["https://one.example.org/a/", "https://two.example.org/"];
    assert_eq!(
        sources.mirrors.ecmwf.unwrap(),
        expected.map(str::to_owned).to_vec()
    );
    assert!(sources.mirrors.gfs.is_none());

    for (mirrors, field, reason) in [
        ("[]", "", "outside"),
        ("[\"http://example.org/\"]", "[0]", "https"),
        ("[\"ftp://example.org/\"]", "[0]", "https"),
        ("[\"example.org/\"]", "[0]", "relative URL"),
        ("[\"https://example.org/files\"]", "[0]", "end with /"),
        ("[\"https://example.org:8443/\"]", "[0]", "port"),
        ("[\"https://user:word@example.org/\"]", "[0]", "credentials"),
        ("[\"https://example.org/?key=1/\"]", "[0]", "query"),
        ("[\"https://example.org/#/\"]", "[0]", "fragment"),
        ("[\"https://127.0.0.1/\"]", "[0]", "public name"),
        ("[\"https://2130706433/\"]", "[0]", "public name"),
        ("[\"https://[::1]/\"]", "[0]", "public name"),
        ("[\"https://localhost/\"]", "[0]", "public name"),
        ("[\"https://metadata/\"]", "[0]", "public name"),
        ("[\"https://mirror.test/\"]", "[0]", "public name"),
        (
            "[\"https://example.org/\", \"https://EXAMPLE.org/\"]",
            "[1]",
            "repeated",
        ),
    ] {
        let changed = section(mirrors);
        let field = format!("sources.mirrors.ecmwf{field}");
        assert_rejected("mirrors-bad", "valley", &[(key, &changed)], &field, reason);
    }
    let unknown = format!("{key}  mirrors: {{nasa: [\"https://example.org/\"]}}\n");
    let file = altered("mirrors-name", "valley", &[(key, &unknown)]);
    assert!(load("valley", &file).is_err());
}

#[test]
fn synthetic_values_are_not_accepted_from_files() {
    let demo = [("terrain: cop30-rgi7", "terrain: cop30-demo-rgi7")];
    let file = altered("synthetic", "project", &demo);
    assert!(load("project", &file).is_err());
    let demo = [("algorithm: baseline-1", "algorithm: synthetic-v1")];
    let file = altered("synthetic", "project", &demo);
    assert!(load("project", &file).is_err());
}

#[test]
fn problems_of_all_three_files_are_reported() {
    let valley = altered("three", "valley", &[("threads: 20", "threads: 0")]);
    let lab = altered("three", "lab", &[("rtt_ms: 300", "rtt_ms: 90000")]);
    let error = load_valley_in_lab(&original("project"), &valley, &lab).unwrap_err();
    let fields: Vec<_> = error
        .problems
        .iter()
        .map(|problem| problem.field.as_deref().unwrap())
        .collect();
    assert_eq!(fields, ["threads", "link.rtt_ms"]);
}

#[test]
fn station_must_be_inside_of_the_area() {
    let (lat, lon) = ("lat: 42.53494", "lon: 74.528937");
    for (from, to, reason) in [
        (lat, "lat: 42.5495", "outside of the area"),
        (lat, "lat: 42.4850", "outside of the area"),
        (lon, "lon: 74.5065", "outside of the area"),
        (lon, "lon: 74.5940", "outside of the area"),
        ("north: 4710825", "north: 4709280", "outside of the area"),
        (lon, "lon: 71.0", "outside of the area"),
        (lon, "lon: 70.0", "UTM zone 43"),
        (lat, "lat: -42.53494", "UTM zone 43"),
    ] {
        assert_rejected("station-area", "project", &[(from, to)], "station", reason);
    }
    let swapped = [(lat, "lat: 74.528937"), (lon, "lon: 42.53494")];
    assert_rejected(
        "station-area",
        "project",
        &swapped,
        "station",
        "UTM zone 43",
    );
}

/// Changes of the settings that put the area and its station elsewhere.
fn moved(zone: &str, edges: [u32; 2], [lon, lat]: [f64; 2]) -> [(&'static str, String); 5] {
    [
        ("EPSG:32643", zone.to_owned()),
        ("west: 459531", format!("west: {}", edges[0])),
        ("north: 4710825", format!("north: {}", edges[1])),
        ("lon: 74.528937", format!("lon: {lon}")),
        ("lat: 42.53494", format!("lat: {lat}")),
    ]
}

#[test]
fn area_may_lie_in_any_northern_zone() {
    for (zone, edges, station, cell) in [
        (
            "EPSG:32643",
            [459_531, 4_710_825],
            [74.528937, 42.53494],
            (51, 59),
        ),
        (
            "EPSG:32644",
            [459_531, 4_710_825],
            [80.528937, 42.53494],
            (51, 59),
        ),
        // Above Zermatt and the top of Everest.
        (
            "EPSG:32632",
            [392_500, 5_096_000],
            [7.6586, 45.9763],
            (123, 119),
        ),
        (
            "EPSG:32645",
            [489_000, 3_099_500],
            [86.925, 27.9881],
            (120, 120),
        ),
        // Beyond the edge of the zone, but not far.
        ("EPSG:32632", [754_500, 5_225_500], [12.4, 47.1], (120, 116)),
        // To the east of the date line, where only the hut may be.
        (
            "EPSG:32601",
            [433_500, 7_123_500],
            [-178.3, 64.2],
            (118, 112),
        ),
    ] {
        let changes = moved(zone, edges, station);
        let changes = changes.each_ref().map(|(from, to)| (*from, to.as_str()));
        let file = altered("zones", "project", &changes);
        let project = load_edge(&file, &original("edge")).unwrap().project;
        let grid = project.area.grid();
        assert_eq!(grid.zone().to_string(), zone);
        assert_eq!((grid.west(), grid.north()), (edges[0], edges[1]));
        let found = project.station_cell().unwrap().unwrap();
        assert_eq!((found.row(), found.col()), cell, "{zone}");
    }
}

#[test]
fn area_far_from_its_zone_is_refused() {
    for (zone, edges, station, reason) in [
        // 3.7 degrees from the meridian.
        (
            "EPSG:32643",
            [800_000, 4_724_000],
            [78.7, 42.5],
            "belongs to EPSG:32644",
        ),
        (
            "EPSG:32643",
            [743_000, 4_713_000],
            [78.0, 42.5],
            "the border of EPSG:32644 and EPSG:32643 goes through it",
        ),
        // The date line.
        (
            "EPSG:32601",
            [290_000, 5_762_000],
            [180.0, 51.9],
            "the border of",
        ),
        ("EPSG:32643", [459_531, 3_000], [74.66, 0.01], "zone 43"),
    ] {
        let changes = moved(zone, edges, station);
        let changes = changes.each_ref().map(|(from, to)| (*from, to.as_str()));
        let file = altered("far-zones", "project", &changes);
        let problems = load("project", &file).unwrap_err().problems;
        let of_area = problems
            .iter()
            .find(|one| one.field.as_deref() == Some("area"));
        let problem = of_area.unwrap_or_else(|| panic!("{zone} {edges:?}: {problems:?}"));
        assert!(problem.reason.contains(reason), "{problem:?}");
    }
}

#[test]
fn temperature_evaluation_is_off_by_default() {
    let settings = load_temp_eval(&original("temp-eval")).unwrap();
    assert_eq!(settings.mode, EvalMode::Off);
    assert_eq!(settings.retain_days, 45);
    let changes = [("mode: \"off\"", "mode: shadow"), ("days: 45", "days: 40")];
    let file = altered("eval-shadow", "temp-eval", &changes);
    let settings = load_temp_eval(&file).unwrap();
    assert_eq!(settings.mode, EvalMode::Shadow);
    assert_eq!(settings.retain_days, 40);
}

/// The method is a part of the experiment, another one needs a new experiment.
#[test]
fn method_of_the_evaluation_is_fixed() {
    for (from, to, field) in [
        ("schema_version: 1", "schema_version: 2", "schema_version"),
        ("temperature-t1", "temperature-t2", "experiment_id"),
        ("\"hut\"", "\"other\"", "station_id"),
        ("days: 45", "days: 39", "retain_days"),
        ("hut-t1", "hut-t2", "qc_version"),
        ("gap_hours: 96", "gap_hours: 95", "history.gap_hours"),
        ("  days: 30", "  days: 31", "history.days"),
        ("min_dates: 10", "min_dates: 9", "history.hour_min_dates"),
        ("min_hours: 240", "min_hours: 1", "history.month_min_hours"),
        ("-15]", "-20]", "evaluation.thresholds_c"),
        ("block_days: 5", "block_days: 1", "evaluation.block_days"),
        ("draws: 2500", "draws: 100", "evaluation.bootstrap_draws"),
        ("seed: 3370", "seed: 1", "evaluation.seed"),
    ] {
        assert_rejected("eval-method", "temp-eval", &[(from, to)], field, "");
    }
}

#[test]
fn evaluation_can_not_publish() {
    for (from, to) in [
        ("mode: \"off\"", "mode: publish"),
        ("mode: \"off\"", "mode: off\nmode: shadow"),
        ("retain_days: 45", "retain_days: 45\npublish: true"),
        ("retain_days: 45", "retain_days: \"45\""),
    ] {
        assert_rejected("eval-publish", "temp-eval", &[(from, to)], "", "");
    }
    assert!(load_temp_eval(Path::new("missing.yaml")).is_err());
}

#[test]
fn window_evaluation_is_off_by_default() {
    let (settings, digest) = load_window_eval(&original("window-eval")).unwrap();
    assert_eq!(settings.mode, EvalMode::Off);
    assert_eq!(settings.native_retention_days, 45);
    assert_eq!(settings.experiment.region_fit_id, None);
    assert_eq!(settings.experiment.max_cold_c, -20.0);
    let changes = [
        ("mode: \"off\"", "mode: shadow"),
        ("days: 45", "days: 25"),
        ("alert_cut: 0.20", "alert_cut: 0"),
        ("move_margin: 0.10", "move_margin: 1.0"),
        ("fit_id: null", "fit_id: rain_2026.v1-a"),
    ];
    let file = altered("window-shadow", "window-eval", &changes);
    let (settings, other) = load_window_eval(&file).unwrap();
    assert_eq!(settings.mode, EvalMode::Shadow);
    let fit = settings.experiment.region_fit_id;
    assert_eq!(fit.as_deref(), Some("rain_2026.v1-a"));
    assert_ne!(digest, other);
}

#[test]
fn limits_of_the_events_can_be_chosen() {
    for limits in [[5.0, -40.0, 0.1], [12.5, -17.5, 2.0], [40.0, 0.0, 50.0]] {
        let [gust, cold, water] = limits;
        let changes = [
            ("gust_ms: 15", &*format!("gust_ms: {gust}")),
            ("cold_c: -20", &*format!("cold_c: {cold}")),
            ("water_mm: 1.0", &*format!("water_mm: {water}")),
        ];
        let file = altered(&format!("window-limits-{gust}"), "window-eval", &changes);
        let found = load_window_eval(&file).unwrap().0.experiment.limits();
        let found = [found.min_gust_ms, found.max_cold_c, found.min_water_mm];
        assert_eq!(found, limits);
    }
}

/// What the operator sees after an update with the file of the former experiment.
#[test]
fn former_settings_of_the_outings_tell_what_to_change() {
    let changes = [
        ("window-w1-hut", "window-w1"),
        ("cold_c: -20", "cold_c: -10"),
    ];
    let file = altered("window-former", "window-eval", &changes);
    let error = load_window_eval(&file).unwrap_err().to_string();
    let told = "experiment_id: must be window-w1-hut, got window-w1: the cold is that of the \
                hut now, look at experiment.max_cold_c as well";
    assert!(error.contains(told), "{error}");
}

#[test]
fn method_of_the_window_evaluation_is_fixed() {
    let long = format!("fit_id: {}", "a".repeat(65));
    for (from, to, field) in [
        ("schema_version: 1", "schema_version: 2", "schema_version"),
        ("window-w1-hut", "window-w2", "experiment_id"),
        // The former experiment does not go on under its name.
        ("window-w1-hut", "window-w1", "experiment_id"),
        ("days: 45", "days: 24", "native_retention_days"),
        ("days: 45", "days: 366", "native_retention_days"),
        (
            "r_utc_hour: 12",
            "r_utc_hour: 11",
            "experiment.anchor_utc_hour",
        ),
        (
            "t_utc_hour: 0",
            "t_utc_hour: 12",
            "experiment.init_utc_hour",
        ),
        ("l_hour: 6", "l_hour: 7", "experiment.start_local_hour"),
        (
            "duration_hours: 12",
            "duration_hours: 18",
            "experiment.duration_hours",
        ),
        (
            "after_hours: 6",
            "after_hours: 5",
            "experiment.split_after_hours",
        ),
        (
            "reserve_hours: 6",
            "reserve_hours: 0",
            "experiment.reserve_hours",
        ),
        ("gust_ms: 15", "gust_ms: 4.9", "experiment.min_gust_ms"),
        ("gust_ms: 15", "gust_ms: 40.1", "experiment.min_gust_ms"),
        ("cold_c: -20", "cold_c: -40.1", "experiment.max_cold_c"),
        ("cold_c: -20", "cold_c: 0.1", "experiment.max_cold_c"),
        // A lost sign.
        ("cold_c: -20", "cold_c: 20", "experiment.max_cold_c"),
        ("water_mm: 1.0", "water_mm: 0.09", "experiment.min_water_mm"),
        ("water_mm: 1.0", "water_mm: 50.1", "experiment.min_water_mm"),
        ("cut: 0.20", "cut: 1.01", "experiment.alert_cut"),
        ("margin: 0.10", "margin: -0.1", "experiment.move_margin"),
        ("limit: 0.20", "limit: 20", "experiment.abstain_limit"),
        (
            "history_days: 21",
            "history_days: 30",
            "experiment.history_days",
        ),
        ("dates: 8", "dates: 7", "experiment.min_history_dates"),
        ("fit_id: null", "fit_id: \"\"", "experiment.region_fit_id"),
        ("fit_id: null", "fit_id: ../fit", "experiment.region_fit_id"),
        ("fit_id: null", long.as_str(), "experiment.region_fit_id"),
    ] {
        assert_rejected("window-method", "window-eval", &[(from, to)], field, "");
    }
}

/// J09: the file is refused as a whole.
#[test]
fn window_evaluation_can_not_publish() {
    for (from, to) in [
        ("mode: \"off\"", "mode: publish"),
        ("mode: \"off\"", "mode: \"off\"\nmode: shadow"),
        ("days: 45", "days: 45\npublish: true"),
        ("days: 45", "days: \"45\""),
        ("alert_cut: 0.20", "alert_cut: \"0.20\""),
        ("alert_cut: 0.20", "alert_cut: .nan"),
        ("  region_fit_id: null\n", ""),
    ] {
        assert_rejected("window-publish", "window-eval", &[(from, to)], "", "");
    }
    assert!(load_window_eval(Path::new("missing.yaml")).is_err());
}

#[test]
fn wind_over_the_relief_is_off_until_it_is_named() {
    let original = load_valley(&original("project"), &original("valley")).unwrap();
    assert!(original.node.terrain.wind.is_none());
    let digest = "ab".repeat(32);
    let section = |change: (&str, &str)| {
        let wind = format!(
            "min_valid_pct: 80\n  wind:\n    file: relief.bin\n    sha256: {digest}\n    \
             height_m: 1000\n    from_ms: 5\n    full_ms: 10"
        );
        assert!(wind.contains(change.0));
        wind.replace(change.0, change.1)
    };
    let changed = section(("", ""));
    let file = altered("relief", "valley", &[("min_valid_pct: 80", &changed)]);
    let loaded = load_valley(&self::original("project"), &file).unwrap();
    let wind = loaded.node.terrain.wind.unwrap();
    assert_eq!(wind.file, file.with_file_name("relief.bin"));
    assert_eq!(wind.sha256.to_string(), digest);
    assert_eq!(
        (wind.height_m, wind.from_ms, wind.full_ms),
        (1000.0, 5.0, 10.0)
    );
    for (from, to, field, reason) in [
        ("height_m: 1000", "height_m: 499", "height_m", "outside"),
        ("height_m: 1000", "height_m: 1501", "height_m", "outside"),
        ("from_ms: 5", "from_ms: -1", "from_ms", "outside"),
        ("from_ms: 5", "from_ms: 9.5", "full_ms", "at least"),
        ("full_ms: 10", "full_ms: 21", "full_ms", "outside"),
        ("relief.bin", "\"\"", "file", "empty"),
    ] {
        let changed = section((from, to));
        let field = format!("terrain.wind.{field}");
        let change = [("min_valid_pct: 80", changed.as_str())];
        assert_rejected("relief-bad", "valley", &change, &field, reason);
    }
    for (from, to) in [
        ("sha256: ab", "sha256: xy"),
        ("height_m: 1000", "height_m: .nan"),
        ("    full_ms: 10", "    full: 10"),
        ("\n    full_ms: 10", ""),
    ] {
        let changed = section((from, to));
        let file = altered("relief-form", "valley", &[("min_valid_pct: 80", &changed)]);
        assert!(load("valley", &file).is_err(), "{to}");
    }
}

/// Files of the hut are older than these keys, an update must not need them.
#[test]
fn names_and_the_background_may_be_left_out() {
    let without = [("  name: Ала-Арча\n", ""), ("  name: Хижина Рацека\n", "")];
    let project = altered("names", "project", &without);
    let edge = altered("names", "edge", &[("  basemap_dir: null\n", "")]);
    for loaded in [
        load_edge(&project, &edge).unwrap(),
        load_edge(&original("project"), &original("edge")).unwrap(),
    ] {
        assert_eq!(loaded.project.area.name, "Ала-Арча");
        assert_eq!(loaded.project.station.name, "Хижина Рацека");
        assert_eq!(loaded.node.map.basemap_dir, None);
    }
    load_valley(&project, &original("valley")).unwrap();
}

#[test]
fn tab_of_departures_is_off_unless_the_settings_of_the_hut_ask_for_it() {
    let edge = load_edge(&original("project"), &original("edge")).unwrap();
    assert!(edge.node.map.departures);
    let usual = DepartureMarks::default();
    assert_eq!(edge.node.map.departure_marks, usual);
    let marks =
        "  departure_marks:\n    min_gust_ms: 15\n    max_cold_c: -20\n    min_water_mm: 1\n";
    let before = altered("tab", "edge", &[("  departures: true\n", ""), (marks, "")]);
    let map = load_edge(&original("project"), &before).unwrap().node.map;
    assert!(!map.departures);
    assert_eq!(map.departure_marks, usual);
    let one = altered("tab-one", "edge", &[("    min_gust_ms: 15\n", "")]);
    let map = load_edge(&original("project"), &one).unwrap().node.map;
    assert_eq!(map.departure_marks, usual);
    for wrong in ["    max_gust_ms: 15\n", "    min_gust_ms: strong\n"] {
        let file = altered("tab-wrong", "edge", &[("    min_gust_ms: 15\n", wrong)]);
        assert!(load_edge(&original("project"), &file).is_err(), "{wrong}");
    }
}

/// The page takes the rules from the browser, the valley has one number for a zone.
#[test]
fn valley_needs_a_zone_whose_clocks_are_never_changed() {
    let plain = load_valley(&original("project"), &original("valley")).unwrap();
    assert_eq!(plain.project.utc_offset().unwrap().seconds(), 6 * 3600);
    for (zone, minutes) in [
        ("UTC", Some(0)),
        ("Asia/Kathmandu", Some(345)),
        ("America/Lima", Some(-300)),
        ("Europe/Zurich", None),
        ("America/Port-au-Prince", None),
        ("Asia/Nowhere", None),
    ] {
        let project = altered("zone", "project", &[("Asia/Bishkek", zone)]);
        let loaded = load_edge(&project, &original("edge")).unwrap();
        assert_eq!(loaded.project.timezone, zone);
        match (load_valley(&project, &original("valley")), minutes) {
            (Ok(loaded), Some(minutes)) => {
                let offset = loaded.project.utc_offset().unwrap();
                assert_eq!(offset.seconds(), minutes * 60, "{zone}");
            }
            (Err(error), None) => {
                assert_eq!(error.problems.len(), 1);
                assert_eq!(error.problems[0].field.as_deref(), Some("timezone"));
                assert!(error.to_string().contains(zone), "{error}");
            }
            (found, _) => panic!("{zone}: {found:?}"),
        }
    }
    for zone in [
        "\"\"",
        "+06:00",
        "Asia/",
        "/Bishkek",
        "Asia/Bish kek",
        "Азия",
    ] {
        let project = altered("zone", "project", &[("Asia/Bishkek", zone)]);
        let problems = load_edge(&project, &original("edge")).unwrap_err().problems;
        assert_eq!(problems[0].field.as_deref(), Some("timezone"), "{zone}");
    }
}

const SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn originals(last: &str) -> String {
    format!(
        "  min_valid_pct: 80\n  originals:\n    surface_sha256: \"{SHA256}\"\n    \
         geoid_sha256: \"{SHA256}\"\n    glaciers_sha256: \"{SHA256}\"\n{last}"
    )
}

#[test]
fn files_of_another_area_are_named_by_their_sums() {
    let plain = load_valley(&original("project"), &original("valley")).unwrap();
    assert!(plain.node.terrain.originals.is_none());
    let line = "  min_valid_pct: 80\n";
    for (last, no_glaciers) in [("", false), ("    no_glaciers: true\n", true)] {
        let text = originals(&format!("    station_geoid_m: 52.3\n{last}"));
        let file = altered("originals", "valley", &[(line, &text)]);
        let loaded = load_valley(&original("project"), &file).unwrap();
        let own = loaded.node.terrain.originals.unwrap();
        assert_eq!(own.surface_sha256.to_string(), SHA256);
        assert_eq!((own.station_geoid_m, own.no_glaciers), (52.3, no_glaciers));
    }
    let field = "terrain.originals.station_geoid_m";
    for height in ["90.5", "-111"] {
        let text = originals(&format!("    station_geoid_m: {height}\n"));
        assert_rejected("originals", "valley", &[(line, &text)], field, "outside");
    }
    // No check may be left out, and no other word is known.
    for (last, reason) in [
        ("", "missing field `station_geoid_m`"),
        (
            "    station_geoid_m: 52.3\n    check: false\n",
            "unknown field",
        ),
    ] {
        let file = altered("originals", "valley", &[(line, &originals(last))]);
        let error = load("valley", &file).unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn stations_of_the_network_are_chosen_by_their_names() {
    let plain = load_valley(&original("project"), &original("valley")).unwrap();
    assert_eq!(plain.node.sources.wis2_stations, None);
    let line = "  wis2_poll_minutes: 10\n";
    let with = |list: &str| format!("{line}  wis2_stations: {list}\n");
    let text = with("[0-417-0-38353, 0-20000-0-36974]");
    let file = altered("wis2", "valley", &[(line, &text)]);
    let loaded = load_valley(&original("project"), &file).unwrap();
    assert_eq!(
        loaded.node.sources.wis2_stations.unwrap(),
        ["0-417-0-38353", "0-20000-0-36974"]
    );
    let many = (0..11).map(|one| format!("0-417-0-{one}"));
    let many = format!("[{}]", many.collect::<Vec<_>>().join(", "));
    let (all, first, second) = (
        "sources.wis2_stations",
        "sources.wis2_stations[0]",
        "sources.wis2_stations[1]",
    );
    for (list, field, reason) in [
        ("[]", all, "outside"),
        (many.as_str(), all, "outside"),
        ("[0-417-0-38353, 0-417-0-38353]", second, "repeated"),
        ("[Bishkek]", first, "WIGOS"),
        ("[\"38353\"]", first, "WIGOS"),
        ("[1-417-0-38353]", first, "WIGOS"),
        ("[0-70000-0-38353]", first, "WIGOS"),
        ("[0--0-38353]", first, "WIGOS"),
        ("[0-417-0-]", first, "WIGOS"),
        ("[\"0-417-0-38353&f=html\"]", first, "WIGOS"),
        ("[0-417-0-12345678901234567]", first, "WIGOS"),
    ] {
        assert_rejected("wis2", "valley", &[(line, &with(list))], field, reason);
    }
}

/// The hut may be there, but the fields of the models end at the date line.
#[test]
fn valley_is_not_at_the_date_line() {
    let place = |crs: &'static str, lon: &'static str| {
        [
            ("EPSG:32643", crs),
            ("west: 459531", "west: 436000"),
            ("north: 4710825", "north: 7122000"),
            ("lat: 42.53494", "lat: 64.19"),
            ("lon: 74.528937", lon),
        ]
    };
    let near = altered("date-line", "project", &place("EPSG:32601", "lon: -178.26"));
    let error = load_valley(&near, &original("valley")).unwrap_err();
    assert!(
        error.to_string().contains("178 degrees from Greenwich"),
        "{error}"
    );
    load_edge(&near, &original("edge")).unwrap();
    // The same metres in the next zone.
    let far = altered("date-line", "project", &place("EPSG:32602", "lon: -172.26"));
    load_valley(&far, &original("valley")).unwrap();
}

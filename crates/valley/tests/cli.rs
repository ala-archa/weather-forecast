use std::process::{Command, Output};

use ala::store::{Limits, Traffic};

fn run(args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_weather-forecast-valley"))
        .args(args)
        .output()
}

#[test]
fn version_reports_package_schema() {
    let out = run(&["--version"]).unwrap();
    assert!(out.status.success());
    let sources = option_env!("ALA_SOURCES").unwrap_or("unknown");
    let version = env!("CARGO_PKG_VERSION");
    let expected =
        format!("weather-forecast-valley {version} (package schema 1, sources {sources})\n");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

#[test]
fn unsupported_arguments_are_rejected() {
    for args in [
        &[][..],
        &["--unknown"],
        &["--version", "extra"],
        &["check-config", "one"],
        &["run-lab"],
        &["replay", "a", "b", "operational", "c", "d", "e"],
        &[
            "outings",
            "a",
            "b",
            "weather-forecast-window-eval.yaml",
            "c",
            "d",
            "e",
        ],
        &["run"],
        &["run", "weather-forecast-project.yaml"],
        &["run", "--lab", "a", "b"],
        &["run", "a", "b", "--window-eval"],
        &["run", "--lab", "a", "b", "c", "--window-eval"],
        &["run", "--lab", "a", "b", "c", "--another", "d"],
        &[
            "run",
            "--lab",
            "a",
            "b",
            "c",
            "--temp-eval",
            "d",
            "--temp-eval",
            "e",
        ],
    ] {
        let out = run(args).unwrap();
        assert_eq!(out.status.code(), Some(2), "args: {args:?}");
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .starts_with("Usage: weather-forecast-valley")
        );
    }
}

#[test]
fn import_is_refused_outside_of_the_stand() {
    let out = run(&[
        "import",
        "weather-forecast-project.yaml",
        "node.yaml",
        "release",
    ])
    .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr).unwrap().contains("--lab"));
}

/// A refusal ends only by the decision of a person.
#[test]
fn host_is_allowed_again_only_after_a_refusal() {
    let dir = std::env::temp_dir().join(format!("valley-allow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let project = format!("{config}/weather-forecast-project.yaml");
    let text = std::fs::read_to_string(format!("{config}/weather-forecast-valley.yaml")).unwrap();
    let root = format!("root: {}", dir.display());
    let text = text.replacen("root: /srv/weather-forecast", &root, 1);
    let node = dir.join("weather-forecast-valley.yaml");
    std::fs::write(&node, text).unwrap();
    let node = node.to_str().unwrap();
    let limits = Limits {
        all: 50_000_000_000,
        nwp: 42_000_000_000,
        service: 2_500_000_000,
    };
    let now = "2026-12-30T00:00:00Z".parse().unwrap();
    let mut traffic = Traffic::open(&dir, limits, now).unwrap();
    traffic.refuse("data.example", 403, now).unwrap();
    drop(traffic);
    let allow = |host| run(&["allow", &project, node, host]).unwrap();
    let out = allow("data.example");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success() && text.contains("403"), "{text}");
    let out = allow("data.example");
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(text.contains("refused nothing"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Before anything is opened or asked.
#[test]
fn fetch_refuses_times_that_are_not_clear() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let project = format!("{config}/weather-forecast-project.yaml");
    let node = format!("{config}/weather-forecast-valley.yaml");
    for source in ["isoc", "wis2"] {
        let fetch = |times: &[&str]| run(&[&["fetch", &project, &node, source], times].concat());
        let out = fetch(&["2026-12-29", "2026-12-30T00:00:00Z"]).unwrap();
        assert_eq!(out.status.code(), Some(1));
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(text.contains("\"2026-12-29\" is not a valid"), "{text}");
        let half = fetch(&["2026-12-29T00:00:00Z"]).unwrap();
        assert_eq!(half.status.code(), Some(2));
    }
}

/// Before the state is opened.
#[test]
fn replay_refuses_unclear_questions() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let [project, node, lab] =
        ["project", "valley", "lab"].map(|name| format!("{config}/weather-forecast-{name}.yaml"));
    let hour = "2026-12-29T06:00:00Z";
    let ask = |kind: &str, to: &str| {
        let out = run(&["replay", &project, &node, kind, hour, to, to, "report"]).unwrap();
        assert_eq!(out.status.code(), Some(1));
        String::from_utf8(out.stderr).unwrap()
    };
    assert!(ask("archive", hour).contains("either operational or simulated"));
    assert!(ask("operational", "2026-12-29T06:30:00Z").contains("not on a whole UTC hour"));
    assert!(ask("operational", "2026-12-29T05:00:00Z").contains("must follow"));
    // The option of the stand comes before the files.
    let of_lab = [
        "replay", "--lab", &lab, &project, &node, "archive", hour, hour, hour, "report",
    ];
    assert_eq!(run(&of_lab).unwrap().status.code(), Some(1));
    assert_eq!(run(&of_lab[..9]).unwrap().status.code(), Some(2));
}

/// Before the state is opened, too.
#[test]
fn outings_need_whole_evenings_and_sound_settings() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let [project, node, lab, window] = ["project", "valley", "lab", "window-eval"]
        .map(|name| format!("{config}/weather-forecast-{name}.yaml"));
    let evening = "2026-12-29T12:00:00Z";
    let ask = |options: &[&str], window: &str, from: &str| {
        let question = [&project, &node, window, from, evening, evening, "report"];
        let out = run(&[&["outings"], options, &question].concat()).unwrap();
        assert_eq!(out.status.code(), Some(1));
        String::from_utf8(out.stderr).unwrap()
    };
    let morning = "2026-12-29T06:00:00Z";
    assert!(ask(&[], &window, morning).contains("the evenings are at 12:00 UTC"));
    assert!(ask(&["--lab", &lab], &window, morning).contains("the evenings are at 12:00 UTC"));
    assert!(ask(&[], &project, evening).contains("weather-forecast-project.yaml"));
}

#[test]
fn check_config_reports_the_result() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let project = format!("{config}/weather-forecast-project.yaml");
    let node = format!("{config}/weather-forecast-valley.yaml");
    let lab = format!("{config}/weather-forecast-lab.yaml");

    let good = run(&["check-config", &project, &node]).unwrap();
    assert_eq!(good.status.code(), Some(0));
    let text = String::from_utf8(good.stdout).unwrap();
    assert!(text.starts_with(
        "mode shadow\nstream area7-shadow-v1\nstation cell [51, 59]\nproject sha256 "
    ));

    let bad = run(&["check-config", &project, &lab]).unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(bad.stdout.is_empty());
    assert!(
        String::from_utf8(bad.stderr)
            .unwrap()
            .contains("weather-forecast-lab.yaml")
    );
}

#[test]
fn check_geodata_reports_the_files() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let project = format!("{root}/config/weather-forecast-project.yaml");
    let node = format!("{root}/config/weather-forecast-valley.yaml");
    let data = format!("{root}/geo/data");

    let good = run(&["check-geodata", &project, &node, &data]).unwrap();
    assert_eq!(good.status.code(), Some(0));
    let text = String::from_utf8(good.stdout).unwrap();
    for line in [
        "heights 2664.09 to 4875.31 m",
        "ice 32.57 %",
        "glaciers 25 of 141, seen 1994-09-01 to 2002-07-10",
        "station cell 3369.31 m, site 3370 m, geoid -37.373 m",
    ] {
        assert!(text.lines().any(|found| found == line), "{line}: {text}");
    }

    let bad = run(&["check-geodata", &project, &node, root]).unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(bad.stdout.is_empty());
    let text = String::from_utf8(bad.stderr).unwrap();
    assert!(text.contains("cop_all.tif"), "{text}");
}

/// The tiles are not in the repository, so only the refusals can be seen here.
#[test]
fn prepare_terrain_refuses_unknown_tiles() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let project = format!("{root}/config/weather-forecast-project.yaml");
    let node = format!("{root}/config/weather-forecast-valley.yaml");
    let data = format!("{root}/geo/data");
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("hma-tiles");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out");
    let refusal = || {
        let paths = [&dir, &out].map(|path| path.to_str().unwrap());
        let args = [
            "prepare-terrain",
            &project,
            &node,
            &data,
            paths[0],
            paths[1],
        ];
        let refused = run(&args).unwrap();
        assert_eq!(refused.status.code(), Some(1));
        assert!(refused.stdout.is_empty() && !out.exists());
        String::from_utf8(refused.stderr).unwrap()
    };
    let tile = dir.join("HMA_DEM8m_MOS_20170716_tile-105.tif");
    let _ = std::fs::remove_file(&tile);
    assert!(refusal().contains("tile-105.tif: No such file"));
    let file = std::fs::File::create(&tile).unwrap();
    file.set_len(160_382_482).unwrap();
    assert!(refusal().contains("160382482 bytes instead of 160382483"));
    // A sparse file of the right size takes no place on the disk.
    file.set_len(160_382_483).unwrap();
    assert!(refusal().contains("not the file that was checked"));
}

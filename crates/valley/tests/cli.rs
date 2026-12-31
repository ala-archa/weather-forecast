use std::process::{Command, Output};

fn run(args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_valley"))
        .args(args)
        .output()
}

#[test]
fn version_reports_package_schema() {
    let out = run(&["--version"]).unwrap();
    assert!(out.status.success());
    let expected = format!("valley {} (package schema 1)\n", env!("CARGO_PKG_VERSION"));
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
                .starts_with("Usage: valley")
        );
    }
}

#[test]
fn run_is_refused_outside_of_the_stand() {
    for args in [&["run"][..], &["run", "project.yaml", "node.yaml"]] {
        let out = run(args).unwrap();
        assert_eq!(out.status.code(), Some(2), "args: {args:?}");
        assert!(String::from_utf8(out.stderr).unwrap().contains("--lab"));
    }
}

/// Before anything is opened or asked.
#[test]
fn fetch_refuses_times_that_are_not_clear() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let project = format!("{config}/project.yaml");
    let node = format!("{config}/valley.yaml");
    let out = run(&[
        "fetch",
        &project,
        &node,
        "isoc",
        "2026-12-29",
        "2026-12-30T00:00:00Z",
    ])
    .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(text.contains("\"2026-12-29\" is not a valid"), "{text}");
}

#[test]
fn check_config_reports_the_result() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let project = format!("{config}/project.yaml");
    let node = format!("{config}/valley.yaml");
    let lab = format!("{config}/lab.yaml");

    let good = run(&["check-config", &project, &node]).unwrap();
    assert_eq!(good.status.code(), Some(0));
    let text = String::from_utf8(good.stdout).unwrap();
    assert!(text.starts_with(
        "mode shadow\nstream compact-shadow-v1\nstation cell [17, 25]\nproject sha256 "
    ));

    let bad = run(&["check-config", &project, &lab]).unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(bad.stdout.is_empty());
    assert!(String::from_utf8(bad.stderr).unwrap().contains("lab.yaml"));
}

#[test]
fn check_geodata_reports_the_files() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let project = format!("{root}/config/project.yaml");
    let node = format!("{root}/config/valley.yaml");
    let data = format!("{root}/doc/ala-archa-rust-spec-v1.0/geo/data");

    let good = run(&["check-geodata", &project, &node, &data]).unwrap();
    assert_eq!(good.status.code(), Some(0));
    let text = String::from_utf8(good.stdout).unwrap();
    for line in [
        "heights 3125.51 to 4875.31 m",
        "ice 38.76 %",
        "glaciers 18 of 141, seen 1994-09-01 to 2002-07-10",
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

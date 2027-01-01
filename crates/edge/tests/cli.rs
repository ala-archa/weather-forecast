use std::process::{Command, Output};

fn run(args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_weather-forecast-edge"))
        .args(args)
        .output()
}

#[test]
fn version_reports_package_schema() {
    let out = run(&["--version"]).unwrap();
    assert!(out.status.success());
    let expected = format!(
        "weather-forecast-edge {} (package schema 1)\n",
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

#[test]
fn unsupported_arguments_are_rejected() {
    for args in [
        &[][..],
        &["--unknown"],
        &["--version", "extra"],
        &["run"],
        &["run", "weather-forecast-project.yaml"],
        &["map"],
        &["map", "--lab", "a", "b"],
        &["check-config", "one"],
        &["run-lab"],
    ] {
        let out = run(args).unwrap();
        assert_eq!(out.status.code(), Some(2), "args: {args:?}");
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .starts_with("Usage: weather-forecast-edge")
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

#[test]
fn check_config_reports_the_result() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let project = format!("{config}/weather-forecast-project.yaml");
    let node = format!("{config}/weather-forecast-edge.yaml");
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

/// A wrong background harms only the look of the map, so an update goes on with it.
#[test]
fn check_config_warns_of_an_unsuitable_background() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let project = format!("{config}/weather-forecast-project.yaml");
    let node = format!("{config}/weather-forecast-edge.yaml");
    let good = run(&["check-config", &project, &node]).unwrap();
    let text = String::from_utf8(good.stdout).unwrap();
    assert!(text.ends_with("\nbackground fits the area\n"), "{text}");

    let other = concat!(env!("CARGO_TARGET_TMPDIR"), "/cli-background.yaml");
    let settings = std::fs::read_to_string(node).unwrap();
    let settings = settings.replace("basemap_dir: null", "basemap_dir: /nowhere");
    std::fs::write(other, settings).unwrap();
    let out = run(&["check-config", &project, other]).unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let warning = "WARNING: the map has no background: /nowhere: base.json";
    assert!(text.contains(warning), "{text}");
}

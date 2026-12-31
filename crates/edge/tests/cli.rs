use std::process::{Command, Output};

fn run(args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_edge")).args(args).output()
}

#[test]
fn version_reports_package_schema() {
    let out = run(&["--version"]).unwrap();
    assert!(out.status.success());
    let expected = format!("edge {} (package schema 1)\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

#[test]
fn unsupported_arguments_are_rejected() {
    for args in [
        &[][..],
        &["--unknown"],
        &["--version", "extra"],
        &["run"],
        &["run", "project.yaml"],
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
                .starts_with("Usage: edge")
        );
    }
}

#[test]
fn import_is_refused_outside_of_the_stand() {
    let out = run(&["import", "project.yaml", "node.yaml", "release"]).unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr).unwrap().contains("--lab"));
}

#[test]
fn check_config_reports_the_result() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let project = format!("{config}/project.yaml");
    let node = format!("{config}/edge.yaml");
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

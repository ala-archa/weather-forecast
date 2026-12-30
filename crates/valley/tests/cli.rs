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
    for args in [&[][..], &["--unknown"], &["--version", "extra"]] {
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

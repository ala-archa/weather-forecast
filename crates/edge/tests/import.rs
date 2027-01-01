//! Installs the synthetic release with the real program.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

use ala::store::FileLock;
use ala::wire::Manifest;

use common::{Edge, complete, fixtures, renumbered, text};

#[test]
fn whole_release_is_installed_and_a_fragment_is_not() {
    let edge = Edge::new("import");
    let output = edge.import(&fixtures());
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output).contains("manifest.json"), "{}", text(&output));

    let output = edge.import(complete());
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(output.stdout, b"release 1 is active\n");
    assert_eq!(edge.active(), Some(1));
    let output = edge.import(complete());
    assert_eq!(output.stdout, b"release 1 is already active\n");

    // The same three objects with a manifest under its usual name.
    let fragment = edge.dir.join("fragment");
    renumbered(&fragment, 2);
    for hour in 2..84 {
        fs::remove_file(fragment.join(format!("h{hour:03}.zst"))).unwrap();
    }
    let output = edge.import(&fragment);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output).contains("object h002 is missing"),
        "{}",
        text(&output)
    );
    assert_eq!(edge.active(), Some(1));

    let _lock = FileLock::acquire(&edge.root().join("lock")).unwrap();
    let output = edge.import(complete());
    assert!(text(&output).contains("held by another process"));
}

#[test]
fn releases_with_and_without_the_relief_in_the_wind_follow_each_other() {
    let edge = Edge::new("import-relief");
    for (seq, wind) in [(1, false), (2, true), (3, false)] {
        let dir = edge.dir.join(format!("new-{seq}"));
        renumbered(&dir, seq);
        let file = dir.join("manifest.json");
        let manifest = Manifest::parse(fs::read(&file).unwrap()).unwrap();
        let mut draft = manifest.release().clone();
        draft.wind = wind.then(|| "relief-0123456789ab".to_owned());
        let manifest = Manifest::build(draft, manifest.objects().to_vec()).unwrap();
        fs::write(file, manifest.body()).unwrap();
        let output = edge.import(&dir);
        assert!(output.status.success(), "{}", text(&output));
        assert_eq!(edge.active(), Some(seq));
    }
}

/// Files of an unfinished release, `None` once it has its final name.
fn written(releases: &Path, seq: u64) -> Option<usize> {
    if releases.join(seq.to_string()).exists() {
        return None;
    }
    let unfinished = fs::read_dir(releases.join(format!(".tmp-{seq}")));
    Some(unfinished.map_or(0, Iterator::count))
}

/// Kills an import as soon as it has written the given number of files, or has given
/// the release its final name.
fn kill_import(test: &str, files: Option<usize>) {
    let edge = Edge::new(test);
    assert!(edge.import(complete()).status.success());
    let releases = edge.root().join("releases");
    // Several attempts hit slightly different moments.
    for seq in 2..=4 {
        let dir = edge.dir.join(format!("release-{seq}"));
        renumbered(&dir, seq);
        let mut child = edge.command(&dir).spawn().unwrap();
        while written(&releases, seq).is_some_and(|count| files.is_none_or(|files| count < files)) {
            assert!(child.try_wait().unwrap().is_none(), "it ended too early");
            thread::sleep(Duration::from_micros(200));
        }
        child.kill().unwrap();
        let stopped = child.wait().unwrap().signal() == Some(9);
        let active = edge.active().unwrap();
        if files.is_some() {
            // Most of the work was still ahead.
            assert!(stopped);
            assert_eq!(active, seq - 1);
        } else {
            assert!(
                active == seq - 1 || active == seq,
                "{active} instead of {seq}"
            );
        }

        // The next attempt ends what the killed one began.
        assert!(edge.import(&dir).status.success());
        assert_eq!(edge.active(), Some(seq));
        assert_eq!(fs::read_dir(&releases).unwrap().count(), 2);
    }
}

#[test]
fn import_killed_at_the_first_file() {
    kill_import("killed-first", Some(1));
}

#[test]
fn import_killed_in_the_middle() {
    kill_import("killed-middle", Some(40));
}

#[test]
fn import_killed_before_the_last_files() {
    kill_import("killed-last", Some(75));
}

#[test]
fn import_killed_after_the_rename() {
    kill_import("killed-renamed", None);
}

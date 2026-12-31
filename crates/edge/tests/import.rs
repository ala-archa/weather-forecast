//! Installs the reference release with the real program.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;

use ala::clock::LabClock;
use ala::domain::Seq;
use ala::store::{FileLock, ReleaseReader};
use ala::wire::Manifest;

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

struct Edge {
    dir: PathBuf,
}

impl Edge {
    fn new(test: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::create_dir_all(dir.join("state")).unwrap();
        for name in ["project", "edge", "lab"] {
            let text = fs::read_to_string(format!("{REPOSITORY}/config/{name}.yaml")).unwrap();
            let text = text.replace("root: ../var/lab", "root: ../state");
            fs::write(dir.join(format!("config/{name}.yaml")), text).unwrap();
        }
        let start = "2026-01-01T00:02:00Z".parse().unwrap();
        LabClock::create(dir.join("state/clock.json"), start).unwrap();
        Self { dir }
    }

    fn command(&self, release: &Path) -> Command {
        let config = self.dir.join("config");
        let mut command = Command::new(env!("CARGO_BIN_EXE_edge"));
        command
            .args(["import", "--lab"])
            .args(["lab", "project", "edge"].map(|name| config.join(format!("{name}.yaml"))))
            .arg(release);
        command
    }

    fn import(&self, release: &Path) -> Output {
        self.command(release).output().unwrap()
    }

    fn root(&self) -> PathBuf {
        self.dir.join("state/edge")
    }

    /// Number of the active release after checking all of it.
    fn active(&self) -> Option<u64> {
        let release = ReleaseReader::new(self.root()).active().unwrap()?;
        release.verify().unwrap();
        Some(release.manifest().release().seq.get())
    }
}

fn fixtures() -> PathBuf {
    Path::new(REPOSITORY).join("doc/ala-archa-rust-spec-v1.0/fixtures")
}

/// The reference release under another number.
fn renumbered(dir: &Path, seq: u64) {
    let source = fixtures().join("complete");
    fs::create_dir_all(dir).unwrap();
    let manifest = Manifest::parse(fs::read(source.join("manifest.json")).unwrap()).unwrap();
    for entry in manifest.objects() {
        let name = format!("{}.zst", entry.id);
        fs::copy(source.join(&name), dir.join(&name)).unwrap();
    }
    let mut draft = manifest.release().clone();
    draft.seq = Seq::try_from(seq).unwrap();
    let manifest = Manifest::build(draft, manifest.objects().to_vec()).unwrap();
    fs::write(dir.join("manifest.json"), manifest.body()).unwrap();
}

fn text(output: &Output) -> String {
    let (out, err) = (&output.stdout, &output.stderr);
    String::from_utf8_lossy(out).into_owned() + &String::from_utf8_lossy(err)
}

#[test]
fn whole_release_is_installed_and_a_fragment_is_not() {
    let edge = Edge::new("import");
    let output = edge.import(&fixtures());
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output).contains("manifest.json"), "{}", text(&output));

    let output = edge.import(&fixtures().join("complete"));
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(output.stdout, b"release 1 is active\n");
    assert_eq!(edge.active(), Some(1));
    let output = edge.import(&fixtures().join("complete"));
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
    let output = edge.import(&fixtures().join("complete"));
    assert!(text(&output).contains("held by another process"));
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
    assert!(edge.import(&fixtures().join("complete")).status.success());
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

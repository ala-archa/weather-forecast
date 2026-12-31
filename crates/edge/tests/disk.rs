//! A disk that is full or takes no writes, scenario A10 of the specification.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::process::Command;

use ala::domain::Mode;
use ala::geo::Grid;
use ala::store::ReleaseStore;
use ala::wire::Expected;

use common::map::Map;
use common::{Edge, fixtures, renumbered, text};

/// The same command in its own mounts, prepared by a script. `$ROOT` is the state directory
/// of the node.
fn with_mounts(edge: &Edge, script: &str, inner: &Command) -> Command {
    let mut command = Command::new("unshare");
    command
        .args(["-rm", "sh", "-euc", script, "sh"])
        .arg(inner.get_program())
        .args(inner.get_args())
        .env("ROOT", edge.root().canonicalize().unwrap());
    command
}

const READ_ONLY: &str = r#"
    mount --bind "$ROOT" "$ROOT"
    mount -o remount,bind,ro "$ROOT"
    if touch "$ROOT/probe"; then exit 9; fi
    exec "$@""#;

fn releases(edge: &Edge) -> Vec<String> {
    let entries = fs::read_dir(edge.root().join("releases")).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

#[test]
fn full_disk_keeps_the_active_release() {
    let edge = Edge::new("disk-full");
    assert!(edge.import(&fixtures().join("complete")).status.success());
    let next = edge.dir.join("release-2");
    renumbered(&next, 2);

    // Room for one release and a half. What is left there is brought back.
    let small = r#"
        mkdir "$ROOT.kept"
        mount --bind "$ROOT" "$ROOT.kept"
        mount -t tmpfs -o size=15m tmpfs "$ROOT"
        cp -a "$ROOT.kept/." "$ROOT"
        code=0
        "$@" || code=$?
        rm -r "$ROOT.kept"/*
        cp -a "$ROOT/." "$ROOT.kept"
        exit "$code""#;
    let output = with_mounts(&edge, small, &edge.command(&next)).output();
    let output = output.unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let told = text(&output);
    assert!(told.contains("No space left on device"), "{told}");
    assert_eq!(edge.active(), Some(1));
    assert_eq!(releases(&edge), ["1"]);

    // Nothing has to be repaired when there is room again.
    let output = edge.import(&next);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(edge.active(), Some(2));
    assert_eq!(releases(&edge), ["1", "2"]);
}

#[test]
fn read_only_database_keeps_the_active_release() {
    let mut map = Map::start("disk-read-only");
    let first = fixtures().join("complete");
    assert!(map.edge.import(&first).status.success());
    let next = map.edge.dir.join("release-2");
    renumbered(&next, 2);

    let database = r#"
        mount --bind "$ROOT/state.db" "$ROOT/state.db"
        mount -o remount,bind,ro "$ROOT/state.db"
        exec "$@""#;
    let import = map.edge.command(&next);
    let output = with_mounts(&map.edge, database, &import).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let told = text(&output);
    assert!(
        told.contains("attempt to write a readonly database"),
        "{told}"
    );
    assert_eq!(map.edge.active(), Some(1));

    // The kernel stops all writes after an error of the disk. The files of the interrupted
    // writer are still there.
    assert!(map.edge.root().join("state.db-wal").exists());
    let inner = map.edge.on_stand("map");
    map.run(with_mounts(&map.edge, READ_ONLY, &inner));
    let answer = map.request("GET", "/map/v1/releases/1/layers/71/t2");
    assert_eq!(answer.code, 200, "{}", map.log());
    let import = map.edge.command(&next);
    let output = with_mounts(&map.edge, READ_ONLY, &import).output().unwrap();
    assert!(text(&output).contains("Read-only file system"));

    assert!(map.edge.import(&next).status.success());
    assert_eq!(map.edge.active(), Some(2));
    assert_eq!(releases(&map.edge), ["1", "2"]);
}

#[test]
fn map_starts_on_a_read_only_disk_after_a_clean_stop() {
    let mut map = Map::start("disk-read-only-start?a=%23#");
    assert!(
        map.edge
            .import(&fixtures().join("complete"))
            .status
            .success()
    );
    map.stop();
    // The last one who had the database open has removed them.
    for name in ["state.db-wal", "state.db-shm"] {
        assert!(!map.edge.root().join(name).exists(), "{name}");
    }
    let inner = map.edge.on_stand("map");
    map.run(with_mounts(&map.edge, READ_ONLY, &inner));
    let answer = map.request("GET", "/map/v1/releases/1/layers/71/t2");
    assert_eq!(answer.code, 200, "{}", map.log());
}

/// Then the last changes are in the log only, and a reader must not pass it by.
#[test]
fn map_reads_the_log_that_an_interrupted_writer_has_left() {
    let mut map = Map::start("disk-read-only-log");
    map.stop();
    let expected = Expected {
        mode: Mode::Synthetic,
        stream: "demo-compact-v1".parse().unwrap(),
        grid: Grid::new(460_551, 4_709_805),
    };
    let root = map.edge.root();
    let mut store = ReleaseStore::open(&root, expected, 120, 2).unwrap();
    let now = "2026-01-01T00:03:00Z".parse().unwrap();
    store.import(&fixtures().join("complete"), now).unwrap();
    let inner = map.edge.on_stand("map");
    map.run(with_mounts(&map.edge, READ_ONLY, &inner));
    let answer = map.request("GET", "/map/v1/releases/1/layers/71/t2");
    assert_eq!(answer.code, 200, "{}", map.log());
    // Until here it was not closed.
    drop(store);
}

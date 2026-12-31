// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::path::Path;

use ala::domain::{Mode, Origin, Quality, Sha256Digest, UtcInstant};
use ala::ingest::{LocalError, LocalSource};
use ala::store::{Admission, Arrival, Ledger};
use common::fresh_dir;

fn index(dir: &Path, items: &str) {
    let text = format!(r#"{{"schema": 1, "items": [{items}]}}"#);
    fs::write(dir.join("index.json"), text).unwrap();
}

#[test]
fn reading_again_admits_nothing_new() {
    let dir = fresh_dir("local-good");
    fs::write(dir.join("t.json"), b"-7.1").unwrap();
    fs::write(dir.join("run.bin"), b"GRIB").unwrap();
    index(
        &dir,
        r#"{"source": "hut", "key": "t/1", "observed_at": "2026-12-30T09:50:00.761Z", "version": 7,
            "quality": "suspect", "file": "t.json"},
           {"source": "gfs025", "key": "run/12", "file": "run.bin"}"#,
    );
    let source = LocalSource::new(&dir);
    let items = source.read().unwrap();
    assert_eq!(items[0].content, b"-7.1");
    assert_eq!(items[0].record.bytes, 4);
    assert!(items.iter().all(|item| item.record.origin == Origin::Demo));
    assert_eq!(items[0].record.sha256, Sha256Digest::of(b"-7.1"));
    assert_eq!(
        items[0].record.observed_at,
        Some("2026-12-30T09:50:00.761Z".parse().unwrap())
    );
    let stated = |index: usize| (items[index].record.version, items[index].record.quality);
    assert_eq!(stated(0), (Some(7), Quality::Suspect));
    assert_eq!(items[1].record.observed_at, None);
    assert_eq!(stated(1), (None, Quality::Ok));

    let mut ledger = Ledger::new(Mode::Synthetic);
    let now: UtcInstant = "2026-12-30T10:20:00Z".parse().unwrap();
    let arrival = Arrival {
        received_at: now,
        stored_at: now,
    };
    for expected in [Admission::New(1), Admission::Repeated(1)] {
        for item in source.read().unwrap() {
            assert_eq!(ledger.admit(item.record, arrival), Ok(expected));
        }
    }
}

#[test]
fn files_outside_of_the_directory_are_refused() {
    let dir = fresh_dir("local-foreign");
    let inner = dir.join("source");
    fs::create_dir_all(inner.join("sub")).unwrap();
    fs::write(dir.join("secret"), b"secret").unwrap();
    fs::write(inner.join("sub/x"), b"x").unwrap();
    symlink(dir.join("secret"), inner.join("link")).unwrap();
    let absolute = dir.join("secret");
    for name in [
        "../secret",
        "sub/x",
        "sub",
        "sub/",
        "./link",
        "link",
        ".",
        "..",
        "",
        absolute.to_str().unwrap(),
    ] {
        index(
            &inner,
            &format!(r#"{{"source": "a", "key": "b", "file": "{name}"}}"#),
        );
        let result = LocalSource::new(&inner).read();
        assert!(
            matches!(result, Err(LocalError::ForeignFile(_))),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn malformed_index_rejects_everything() {
    let dir = fresh_dir("local-malformed");
    fs::write(dir.join("x"), b"x").unwrap();
    let good = r#"{"source": "a", "key": "b", "file": "x"}"#;
    index(&dir, good);
    assert_eq!(LocalSource::new(&dir).read().unwrap().len(), 1);

    for bad in [
        r#"{"source": "a", "key": "c", "file": "x", "ready_at": "2026-12-30T09:50:00Z"}"#,
        r#"{"source": "a", "key": "c", "file": "x", "origin": "live"}"#,
        r#"{"source": "a", "key": "c", "file": "x", "observed_at": "2026-12-30 09:50"}"#,
        r#"{"source": "a", "key": "c", "file": "x", "quality": "good"}"#,
        r#"{"source": "a", "key": "c", "file": "x", "version": -1}"#,
        r#"{"source": "a/b", "key": "c", "file": "x"}"#,
        r#"{"source": "a", "key": "", "file": "x"}"#,
        r#"{"source": "a", "key": "c"}"#,
        r#"{"source": "a", "key": "c", "key": "d", "file": "x"}"#,
    ] {
        index(&dir, &format!("{good}, {bad}"));
        let result = LocalSource::new(&dir).read();
        assert!(matches!(result, Err(LocalError::Index(_))), "{bad}");
    }

    index(&dir, &format!("{good}, {good}"));
    let repeated = LocalSource::new(&dir).read();
    assert!(matches!(repeated, Err(LocalError::Repeated(..))));

    index(&dir, r#"{"source": "a", "key": "b", "file": "absent"}"#);
    let absent = LocalSource::new(&dir).read();
    assert!(matches!(absent, Err(LocalError::Read(..))));

    fs::write(dir.join("index.json"), r#"{"schema": 2, "items": []}"#).unwrap();
    let schema = LocalSource::new(&dir).read();
    assert!(matches!(schema, Err(LocalError::Schema(2))));

    fs::remove_file(dir.join("index.json")).unwrap();
    assert!(matches!(
        LocalSource::new(&dir).read(),
        Err(LocalError::Read(..))
    ));
}

#[test]
fn size_limits() {
    let dir = fresh_dir("local-size");
    // Sparse files take no space on disk.
    let sized = |name: &str, bytes: u64| {
        File::create(dir.join(name))
            .unwrap()
            .set_len(bytes)
            .unwrap();
    };
    sized("limit", 32_000_000);
    index(&dir, r#"{"source": "a", "key": "b", "file": "limit"}"#);
    assert!(LocalSource::new(&dir).read().is_ok());
    sized("limit", 32_000_001);
    assert!(matches!(
        LocalSource::new(&dir).read(),
        Err(LocalError::Read(..))
    ));
}

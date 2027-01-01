#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use super::*;
use crate::domain::{Flags, Mode};
use crate::geo::{Grid, Zone};
use crate::store::schema::COMPATIBLE;
use crate::wire::{BLOCK_BYTES, MissingBlocks};
use crate::wire::{Draft, Hour, HourField, Packed, SourceRun, Static, StaticField};

const HOURS: u32 = 72;
const KEEP: u32 = 2;
const NOW: &str = "2026-01-01T12:00:00Z";

/// Release that carries its number in the temperature of every hour.
#[derive(Clone)]
struct Sample {
    manifest: Manifest,
    terrain: Packed,
    hour: Packed,
}

impl Sample {
    fn new(seq: u32) -> Self {
        Self::with(seq, |_| {}, |_| {})
    }

    fn with(seq: u32, edit: impl Fn(&mut Draft), change: impl Fn(&mut Hour)) -> Self {
        let mut terrain = Static::missing();
        let mut hour = Hour::missing();
        for cell in Grid::cells() {
            let mut set = |field, value| hour.set(field, cell, Some(value)).unwrap();
            set(HourField::T2, f64::from(seq));
            set(HourField::Flags, f64::from(Flags::SYNTHETIC.code()));
            terrain
                .set(StaticField::Height, cell, Some(3000.0))
                .unwrap();
        }
        change(&mut hour);
        let mut draft = Draft {
            mode: Mode::Synthetic,
            stream: "test".parse().unwrap(),
            seq: Seq::try_from(u64::from(seq)).unwrap(),
            anchor: "2026-01-01T10:00:00Z".parse().unwrap(),
            generated: "2026-01-01T10:02:00Z".parse().unwrap(),
            grid: Grid::new(Zone::DEFAULT, 459_531, 4_710_825),
            algorithm: "test".to_owned(),
            terrain: "test".to_owned(),
            wind: None,
            sources: vec![SourceRun {
                id: "test".parse().unwrap(),
                init: "2026-01-01T00:00:00Z".parse().unwrap(),
                ready: "2026-01-01T06:00:00Z".parse().unwrap(),
            }],
        };
        edit(&mut draft);
        let terrain = Packed::of_static(&terrain).unwrap();
        let hour = Packed::of_hour(0, &hour).unwrap();
        let hours = (0..HOURS).map(|offset| ObjectEntry {
            id: ObjectId::hour(offset).unwrap(),
            ..hour.entry.clone()
        });
        let entries = [terrain.entry.clone()].into_iter().chain(hours).collect();
        Self {
            manifest: Manifest::build(draft, entries).unwrap(),
            terrain,
            hour,
        }
    }

    fn read(&self, entry: &ObjectEntry) -> io::Result<Vec<u8>> {
        Ok(match entry.id {
            ObjectId::Static => self.terrain.bytes.clone(),
            ObjectId::Hour(_) => self.hour.bytes.clone(),
        })
    }

    /// Announces the release and sends all its blocks, the last ones first.
    fn send(&self, store: &mut ReleaseStore) {
        let missing = store.register(&self.manifest, now(), PLENTY).unwrap();
        for object in missing.missing.iter().rev() {
            assert_eq!(object.blocks, [0]);
            let bytes = match object.id {
                ObjectId::Static => &self.terrain.bytes,
                ObjectId::Hour(_) => &self.hour.bytes,
            };
            let id = BlockId {
                object: object.id,
                block: 0,
            };
            let digest = Sha256Digest::of(bytes);
            store
                .put_block(missing.seq, id, digest, bytes, now(), PLENTY)
                .unwrap();
        }
    }

    fn commit(&self, store: &mut ReleaseStore) -> Result<Installed, ReleaseError> {
        store.commit(self.manifest.release().seq, self.manifest.sha256(), now())
    }

    fn install(&self, store: &mut ReleaseStore) -> Result<Installed, ReleaseError> {
        store.install(self.manifest.clone(), now(), |entry| self.read(entry))
    }
}

fn now() -> UtcInstant {
    NOW.parse().unwrap()
}

fn expected() -> Expected {
    Expected {
        mode: Mode::Synthetic,
        stream: "test".parse().unwrap(),
        grid: Grid::new(Zone::DEFAULT, 459_531, 4_710_825),
    }
}

/// State directory of one test.
struct Root(PathBuf);

impl Root {
    fn new(test: &str) -> Self {
        let name = format!("ala-releases-{test}-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        remove_dir(&root).unwrap();
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn open(&self) -> ReleaseStore {
        ReleaseStore::open(&self.0, expected(), 120, KEEP).unwrap()
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.join(RELEASES).join(path)
    }

    /// Number of the active release after reading all of it.
    fn active(&self) -> Option<u64> {
        let release = ReleaseReader::new(&self.0).active().unwrap()?;
        release.verify().unwrap();
        let seq = release.manifest().release().seq.get();
        assert_eq!(numbers(&release).unwrap(), [seq as f64].into());
        Some(seq)
    }

    fn names(&self) -> BTreeSet<String> {
        fs::read_dir(self.path(""))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = remove_dir(&self.0);
    }
}

/// Numbers found in the temperature of some hours, as integers in the text form.
fn numbers(release: &StoredRelease) -> Result<Numbers, ReleaseError> {
    let cell = crate::geo::Cell::new(51, 59).unwrap();
    let mut found = Vec::new();
    for offset in (0..HOURS).step_by(10) {
        let id = ObjectId::hour(offset).unwrap();
        let Some(Object::Hour(hour)) = release.object(id)? else {
            panic!("{id} is absent");
        };
        found.push(hour.get(HourField::T2, cell).unwrap());
    }
    found.dedup();
    Ok(Numbers(found))
}

#[derive(Debug, PartialEq)]
struct Numbers(Vec<f64>);

impl<const N: usize> From<[f64; N]> for Numbers {
    fn from(numbers: [f64; N]) -> Self {
        Self(numbers.into())
    }
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|&name| name.to_owned()).collect()
}

const STEPS: [(Step, u64); 6] = [
    (Step::ObjectWritten, 2),
    (Step::Synced, 2),
    (Step::Renamed, 2),
    (Step::BeforeCommit, 2),
    (Step::Committed, 3),
    (Step::Removing, 3),
];

/// Not a test by itself: `stopped_process_leaves_a_whole_release` runs it in another
/// process and gives it the directory and the step at which it has to die.
#[test]
fn child_that_is_killed() {
    let (Ok(root), Ok(step)) = (
        std::env::var("ALA_KILL_ROOT"),
        std::env::var("ALA_KILL_STEP"),
    ) else {
        return;
    };
    let sample = Sample::new(3);
    let mut store = ReleaseStore::open(Path::new(&root), expected(), 120, KEEP).unwrap();
    let mut objects = 0;
    let read = |entry: &ObjectEntry| sample.read(entry);
    let on_step = |reached| {
        objects += u32::from(reached == Step::ObjectWritten);
        let in_the_middle = reached != Step::ObjectWritten || objects == HOURS / 2;
        if format!("{reached:?}") == step && in_the_middle {
            let pid = std::process::id().to_string();
            Command::new("kill").args(["-9", &pid]).status().unwrap();
            thread::sleep(Duration::from_secs(10));
        }
    };
    let manifest = sample.manifest.clone();
    if std::env::var_os("ALA_KILL_COMMIT").is_some() {
        let seq = manifest.release().seq;
        store.commit_with(seq, manifest.sha256(), now(), on_step)
    } else {
        store.install_with(manifest, now(), read, on_step)
    }
    .unwrap();
    panic!("step {step} was not reached");
}

#[test]
fn stopped_process_leaves_a_whole_release() {
    // Every step has its own directory and process.
    thread::scope(|scope| {
        for (step, active) in STEPS {
            scope.spawn(move || stop_at(step, active, false));
            scope.spawn(move || stop_at(step, active, true));
        }
    });
}

fn stop_at(step: Step, active: u64, is_commit: bool) {
    use std::os::unix::process::ExitStatusExt;

    let root = Root::new(&format!("{step:?}-{is_commit}"));
    let mut store = root.open();
    for seq in [1, 2] {
        assert_eq!(
            Sample::new(seq).install(&mut store).unwrap(),
            Installed::New
        );
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    if is_commit {
        Sample::new(3).send(&mut store);
        command.env("ALA_KILL_COMMIT", "");
    }
    drop(store);

    let output = command
        .args(["--exact", "store::releases::tests::child_that_is_killed"])
        .env("ALA_KILL_ROOT", &root.0)
        .env("ALA_KILL_STEP", format!("{step:?}"))
        .output()
        .unwrap();
    assert_eq!(output.status.signal(), Some(9), "{step:?}: {output:?}");

    // Before and after the next start of the writer.
    assert_eq!(root.active(), Some(active), "{step:?}");
    let mut store = root.open();
    assert_eq!(root.active(), Some(active), "{step:?}");
    let pending = if is_commit && active == 2 { 3 } else { 0 };
    let high_water = active.max(pending);
    assert_eq!(
        numbers_of(&store),
        (active, pending, high_water),
        "{step:?}"
    );
    let kept = if active == 2 { ["1", "2"] } else { ["2", "3"] };
    assert_eq!(root.names(), names(&kept), "{step:?}");

    // Nothing has to be sent again.
    if is_commit {
        let expected = if active == 2 {
            Installed::New
        } else {
            Installed::Unchanged
        };
        assert_eq!(Sample::new(3).commit(&mut store).unwrap(), expected);
    } else {
        Sample::new(3).install(&mut store).unwrap();
    }
    assert_eq!(root.active(), Some(3));
    assert_eq!(root.names(), names(&["2", "3"]));
    assert_eq!(numbers_of(&store), (3, 0, 3));
}

#[test]
fn reader_never_mixes_releases() {
    let root = Root::new("mix");
    let mut store = root.open();
    let samples: Vec<_> = (1..=12).map(Sample::new).collect();
    samples[0].install(&mut store).unwrap();
    let done = AtomicBool::new(false);
    let seen = thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut seen = BTreeSet::new();
            while !done.load(Ordering::Relaxed) {
                let release = match ReleaseReader::new(&root.0).active() {
                    Ok(release) => release.unwrap(),
                    Err(ReleaseError::Gone(_)) => continue,
                    Err(error) => panic!("{error}"),
                };
                let seq = release.manifest().release().seq.get();
                match numbers(&release) {
                    Ok(found) => assert_eq!(found, [seq as f64].into()),
                    Err(ReleaseError::Gone(gone)) => assert_eq!(gone.get(), seq),
                    Err(error) => panic!("{error}"),
                }
                assert!(seen.last().is_none_or(|last| *last <= seq));
                seen.insert(seq);
            }
            seen
        });
        for (sample, is_commit) in samples[1..].iter().zip([true, false].into_iter().cycle()) {
            if is_commit {
                sample.send(&mut store);
                sample.commit(&mut store).unwrap();
            } else {
                sample.install(&mut store).unwrap();
            }
        }
        done.store(true, Ordering::Relaxed);
        reader.join().unwrap()
    });
    assert!(seen.len() > 3, "{seen:?}");
    assert_eq!(root.active(), Some(12));
    assert_eq!(root.names(), names(&["11", "12"]));
}

#[test]
fn held_release_is_whole_or_gone() {
    let root = Root::new("held");
    let mut store = root.open();
    assert_eq!(root.active(), None);
    Sample::new(1).install(&mut store).unwrap();
    let held = ReleaseReader::new(&root.0).active().unwrap().unwrap();
    Sample::new(2).install(&mut store).unwrap();
    assert_eq!(numbers(&held).unwrap(), [1.0].into());
    Sample::new(3).install(&mut store).unwrap();
    assert!(matches!(numbers(&held), Err(ReleaseError::Gone(seq)) if seq.get() == 1));
    let id = ObjectId::hour(HOURS).unwrap();
    let last = ReleaseReader::new(&root.0).active().unwrap().unwrap();
    assert_eq!(last.object(id).unwrap(), None);
}

#[test]
fn release_is_found_by_its_number_while_it_is_kept() {
    let root = Root::new("by-number");
    let reader = ReleaseReader::new(&root.0);
    let find = |number: u64| {
        let release = reader.release(Seq::try_from(number).unwrap());
        release.map(|found| found.map(|found| found.manifest().release().seq.get()))
    };
    let is_gone =
        |number| matches!(find(number), Err(ReleaseError::Gone(seq)) if seq.get() == number);
    assert_eq!(find(1).unwrap(), None);
    let mut store = root.open();
    assert_eq!(find(1).unwrap(), None);
    // The numbers 3 and 4 are skipped.
    for seq in [1, 2, 5] {
        Sample::new(seq).install(&mut store).unwrap();
        assert_eq!(find(u64::from(seq)).unwrap(), Some(u64::from(seq)));
    }
    assert_eq!(find(2).unwrap(), Some(2));
    assert!(is_gone(1) && is_gone(3) && is_gone(4));
    assert_eq!(find(6).unwrap(), None);
    assert_eq!(find(Seq::LAST.get()).unwrap(), None);
    // Known to the database, but its files are lost.
    fs::remove_dir_all(root.path("2")).unwrap();
    assert!(matches!(find(2), Err(ReleaseError::Damaged { .. })));
}

#[test]
fn numbers_only_grow() {
    let root = Root::new("numbers");
    let mut store = root.open();
    let five = Sample::new(5);
    assert_eq!(five.install(&mut store).unwrap(), Installed::New);
    assert_eq!(five.install(&mut store).unwrap(), Installed::Unchanged);

    let other = Sample::with(5, |draft| draft.algorithm = "other".to_owned(), |_| {});
    let result = other.install(&mut store);
    assert!(matches!(result, Err(ReleaseError::Conflict(_))));

    Sample::new(7).install(&mut store).unwrap();
    drop(store);
    let mut store = root.open();
    for seq in [1, 5, 6] {
        let result = Sample::new(seq).install(&mut store);
        assert!(
            matches!(result, Err(ReleaseError::OldNumber { high_water: 7, .. })),
            "{seq}: {result:?}"
        );
    }
    let earlier = |draft: &mut Draft| draft.anchor = "2026-01-01T09:00:00Z".parse().unwrap();
    let result = Sample::with(8, earlier, |_| {}).install(&mut store);
    assert!(matches!(result, Err(ReleaseError::OldAnchor { .. })));

    // The number stays taken even when the active release is an older one.
    let database = Connection::open(root.0.join(DATABASE)).unwrap();
    database.execute("UPDATE state SET active = 5", []).unwrap();
    let result = Sample::new(6).install(&mut store);
    assert!(matches!(result, Err(ReleaseError::OldNumber { .. })));
    assert_eq!(root.names(), names(&["5", "7"]));
}

#[test]
fn refused_release_changes_nothing() {
    let root = Root::new("refused");
    let mut store = root.open();
    Sample::new(1).install(&mut store).unwrap();
    let mut check = |sample: Sample, what: &str| {
        let result = sample.install(&mut store);
        assert!(result.is_err(), "{what}");
        assert_eq!(root.active(), Some(1), "{what}");
        assert_eq!(root.names(), names(&["1"]), "{what}");
        assert_eq!(store.state().unwrap().high_water, 1, "{what}");
        result.unwrap_err()
    };

    for mode in [Mode::Shadow, Mode::Operational] {
        let sample = Sample::with(2, |draft| draft.mode = mode, |_| {});
        let error = check(sample, "mode");
        assert!(matches!(error, ReleaseError::NotAdmitted(_)));
    }
    let foreign = |draft: &mut Draft| draft.stream = "other".parse().unwrap();
    let error = check(Sample::with(2, foreign, |_| {}), "stream");
    assert!(matches!(error, ReleaseError::NotAdmitted(_)));
    let future = |draft: &mut Draft| draft.generated = "2026-01-01T12:02:01Z".parse().unwrap();
    let error = check(Sample::with(2, future, |_| {}), "future");
    assert!(matches!(error, ReleaseError::NotAdmitted(_)));

    let at = crate::geo::Cell::new(234, 234).unwrap();
    let unmarked = |hour: &mut Hour| hour.set(HourField::Flags, at, Some(0.0)).unwrap();
    let error = check(Sample::with(2, |_| {}, unmarked), "synthetic flag");
    assert!(error.to_string().ends_with("of another mode at [234, 234]"));

    let mut damaged = Sample::new(2);
    damaged.hour.bytes[20] ^= 1;
    let error = check(damaged, "digest").to_string();
    assert!(error.contains("object h000: SHA-256"), "{error}");

    let sample = Sample::new(2);
    let result = store.install(sample.manifest.clone(), now(), |entry| {
        match entry.id.to_string().as_str() {
            "h050" => Err(io::ErrorKind::NotFound.into()),
            _ => sample.read(entry),
        }
    });
    let missing = VerifyError::Missing(ObjectId::hour(50).unwrap()).to_string();
    assert!(result.unwrap_err().to_string().ends_with(&missing));
    assert_eq!(root.names(), names(&["1"]));
    // The number is still free.
    sample.install(&mut store).unwrap();
}

#[test]
fn written_files_are_checked_and_not_their_source() {
    let root = Root::new("written");
    let mut store = root.open();
    let sample = Sample::new(1);
    let read = |entry: &ObjectEntry| sample.read(entry);
    let file = root.path(".tmp-1/h003.zst");
    let result = store.install_with(sample.manifest.clone(), now(), read, |step| {
        if step == Step::Synced {
            fs::write(&file, b"spoiled").unwrap();
        }
    });
    assert!(matches!(result, Err(ReleaseError::Invalid(_))));
    assert_eq!(root.active(), None);
}

#[test]
fn spoiled_files_are_never_shown() {
    let root = Root::new("spoiled");
    let mut store = root.open();
    Sample::new(1).install(&mut store).unwrap();
    let reader = ReleaseReader::new(&root.0);
    let release = reader.active().unwrap().unwrap();
    let hour = ObjectId::hour(0).unwrap();
    let is_damaged = |error| matches!(error, ReleaseError::Damaged { .. });

    let file = root.path("1/h000.zst");
    let good = fs::read(&file).unwrap();
    let mut changed = good.clone();
    changed[30] ^= 1;
    for bytes in [&changed[..], &good[1..], &[&good[..], b"x"].concat()] {
        fs::write(&file, bytes).unwrap();
        assert!(is_damaged(release.object(hour).unwrap_err()));
        assert!(is_damaged(release.verify().unwrap_err()));
        assert!(release.object(ObjectId::Static).is_ok());
    }
    fs::remove_file(&file).unwrap();
    assert!(is_damaged(release.object(hour).unwrap_err()));

    let file = root.path("1/manifest.json");
    let mut body = fs::read(&file).unwrap();
    body.push(b' ');
    fs::write(&file, body).unwrap();
    assert!(is_damaged(reader.active().unwrap_err()));
    fs::remove_dir_all(root.path("1")).unwrap();
    assert!(is_damaged(reader.active().unwrap_err()));

    // A newer release repairs the node.
    Sample::new(2).install(&mut store).unwrap();
    assert_eq!(root.active(), Some(2));
}

#[test]
fn only_own_leftovers_are_removed() {
    let root = Root::new("leftovers");
    let mut store = root.open();
    Sample::new(1).install(&mut store).unwrap();
    drop(store);
    for dir in ["2", ".tmp-2", "notes", "02", ".tmp-notes", "0"] {
        fs::create_dir(root.path(dir)).unwrap();
        fs::write(root.path(dir).join("file"), "").unwrap();
    }
    root.open();
    assert_eq!(
        root.names(),
        names(&["1", "notes", "02", ".tmp-notes", "0"])
    );
}

#[test]
fn foreign_or_lost_database_is_refused() {
    let root = Root::new("database");
    let mut store = root.open();
    Sample::new(1).install(&mut store).unwrap();
    let setting = |name| -> String {
        let query = |row: &rusqlite::Row<'_>| row.get::<_, rusqlite::types::Value>(0);
        let value = store.database.pragma_query_value(None, name, query);
        format!("{:?}", value.unwrap())
    };
    assert_eq!(setting("journal_mode"), "Text(\"wal\")");
    assert_eq!(setting("synchronous"), "Integer(2)");
    drop(store);

    let open = || ReleaseStore::open(&root.0, expected(), 120, KEEP);
    let version = |number: i64| {
        let database = Connection::open(root.0.join(DATABASE)).unwrap();
        database
            .pragma_update(None, "user_version", number)
            .unwrap();
    };
    version(COMPATIBLE);
    assert!(matches!(open(), Err(ReleaseError::DatabaseVersion(found)) if found == COMPATIBLE));
    let result = ReleaseReader::new(&root.0).active();
    assert!(matches!(result, Err(ReleaseError::DatabaseVersion(found)) if found == COMPATIBLE));
    version(3);
    assert_eq!(root.active(), Some(1));

    fs::remove_file(root.0.join(DATABASE)).unwrap();
    assert!(matches!(open(), Err(ReleaseError::DatabaseLost(_))));
    assert_eq!(root.names(), names(&["1"]));
}

/// Releases of another grid are whole. They must be neither shown nor removed as damaged.
#[test]
fn releases_of_another_grid_are_refused_and_kept() {
    let size: fn(&mut serde_json::Value) = |grid| {
        assert_eq!((&grid["cols"], &grid["rows"]), (&235.into(), &235.into()));
        grid["cols"] = 167.into();
        grid["rows"] = 167.into();
    };
    // The same metres in another zone.
    let zone: fn(&mut serde_json::Value) = |grid| grid["epsg"] = 32_644.into();
    for (what, change) in ["former", "active", "pending"]
        .into_iter()
        .flat_map(|what| [(what, size), (what, zone)])
    {
        let root = Root::new(&format!("grid-{what}"));
        let mut store = root.open();
        for seq in [1, 2] {
            Sample::new(seq).install(&mut store).unwrap();
        }
        let third = Sample::new(3);
        store.register(&third.manifest, now(), PLENTY).unwrap();
        drop(store);
        let other = |body: &[u8]| {
            let mut body: serde_json::Value = serde_json::from_slice(body).unwrap();
            change(&mut body["grid"]);
            serde_json::to_vec(&body).unwrap()
        };
        let database = Connection::open(root.0.join(DATABASE)).unwrap();
        if what == "pending" {
            let body = other(third.manifest.body());
            database
                .execute("UPDATE pending SET manifest = ?1", [body])
                .unwrap();
        } else {
            let seq = if what == "former" { 1 } else { 2 };
            let path = root.path(&format!("{seq}/{MANIFEST}"));
            let body = other(&fs::read(&path).unwrap());
            fs::write(&path, &body).unwrap();
            let changed = database.execute(
                "UPDATE releases SET manifest_sha256 = ?1 WHERE seq = ?2",
                (Sha256Digest::of(&body).to_string(), seq),
            );
            assert_eq!(changed.unwrap(), 1);
        }
        drop(database);
        let result = ReleaseStore::open(&root.0, expected(), 120, KEEP);
        assert!(matches!(result, Err(ReleaseError::OtherGrid(_))), "{what}");
        assert_eq!(root.names(), names(&["1", "2"]), "{what}");
        let database = Connection::open(root.0.join(DATABASE)).unwrap();
        let count = |table| -> i64 {
            let text = format!("SELECT count(*) FROM {table}");
            database.query_row(&text, [], |row| row.get(0)).unwrap()
        };
        assert_eq!((count("releases"), count("pending")), (2, 1), "{what}");
    }
}

const PLENTY: u64 = 1 << 30;

/// Active and announced numbers with the largest one.
fn numbers_of(store: &ReleaseStore) -> (u64, u64, u64) {
    let state = store.state().unwrap();
    let get = |seq: Option<Seq>| seq.map_or(0, Seq::get);
    (get(state.active), get(state.pending), state.high_water)
}

#[test]
fn announced_release_takes_its_number_only() {
    let root = Root::new("announced");
    let mut store = root.open();
    Sample::new(1).install(&mut store).unwrap();
    let three = Sample::new(3).manifest;
    let missing = store.register(&three, now(), PLENTY).unwrap();
    assert_eq!(missing, Missing::except(&three, |_| false));
    assert_eq!(missing.missing.len(), HOURS as usize + 1);
    assert_eq!(numbers_of(&store), (1, 3, 3));
    assert_eq!(root.active(), Some(1));

    // The same again, also after a restart.
    assert_eq!(store.register(&three, now(), PLENTY).unwrap(), missing);
    drop(store);
    let mut store = root.open();
    assert_eq!(store.register(&three, now(), PLENTY).unwrap(), missing);
    assert_eq!(store.missing(three.release().seq).unwrap(), missing);
    // It is being received already, so the space is not asked for once more.
    assert_eq!(store.register(&three, now(), 0).unwrap(), missing);

    // Each kind of a wrong number has its own answer.
    let other = Sample::with(3, |draft| draft.algorithm = "other".to_owned(), |_| {}).manifest;
    let result = store.register(&other, now(), PLENTY);
    assert!(matches!(result, Err(ReleaseError::Conflict(_))));
    let result = store.register(&Sample::new(2).manifest, now(), PLENTY);
    assert!(matches!(
        result,
        Err(ReleaseError::OldNumber { high_water: 3, .. })
    ));
    let other = Sample::with(1, |draft| draft.algorithm = "other".to_owned(), |_| {}).manifest;
    let result = store.register(&other, now(), PLENTY);
    assert!(matches!(result, Err(ReleaseError::Conflict(_))));
    let active = store
        .register(&Sample::new(1).manifest, now(), PLENTY)
        .unwrap();
    assert!(active.missing.is_empty());
    assert_eq!(numbers_of(&store), (1, 3, 3));

    // A newer one takes its place, the old number is not free again.
    store
        .register(&Sample::new(5).manifest, now(), PLENTY)
        .unwrap();
    assert_eq!(numbers_of(&store), (1, 5, 5));
    let result = store.register(&three, now(), PLENTY);
    assert!(matches!(
        result,
        Err(ReleaseError::OldNumber { high_water: 5, .. })
    ));
    let find = |number: u64| store.missing(Seq::try_from(number).unwrap());
    assert!(find(1).unwrap().missing.is_empty());
    assert!(matches!(find(3), Err(ReleaseError::Gone(_))));
    assert!(matches!(find(6), Err(ReleaseError::Unknown(_))));

    // What has become active or was overtaken is not awaited any longer.
    Sample::new(6).install(&mut store).unwrap();
    assert_eq!(numbers_of(&store), (6, 0, 6));
}

#[test]
fn refused_announcement_changes_nothing() {
    let root = Root::new("announcement");
    let mut store = root.open();
    Sample::new(1).install(&mut store).unwrap();
    store
        .register(&Sample::new(2).manifest, now(), PLENTY)
        .unwrap();
    let foreign = |draft: &mut Draft| draft.stream = "other".parse().unwrap();
    let shadow = |draft: &mut Draft| draft.mode = Mode::Shadow;
    let future = |draft: &mut Draft| draft.generated = "2026-01-01T12:02:01Z".parse().unwrap();
    let earlier = |draft: &mut Draft| draft.anchor = "2026-01-01T09:00:00Z".parse().unwrap();
    let edits: [&dyn Fn(&mut Draft); 4] = [&foreign, &shadow, &future, &earlier];
    for edit in edits {
        let sample = Sample::with(3, edit, |_| {});
        store.register(&sample.manifest, now(), PLENTY).unwrap_err();
        assert_eq!(numbers_of(&store), (1, 2, 2));
    }
    let three = Sample::new(3).manifest;
    let needed = space_for(&three);
    // The blocks and the copy that is made of them.
    let sizes = three.objects().iter().map(|entry| u64::from(entry.bytes));
    assert_eq!(needed, 2 * sizes.sum::<u64>());
    let result = store.register(&three, now(), needed - 1);
    assert!(matches!(result, Err(ReleaseError::NoSpace { .. })));
    assert_eq!(numbers_of(&store), (1, 2, 2));

    // An unfinished release is not continued after its last hour.
    let late = "2026-01-04T10:00:00Z".parse().unwrap();
    let result = store.register(&Sample::new(2).manifest, late, PLENTY);
    assert!(matches!(result, Err(ReleaseError::NotAdmitted(_))));
    store.register(&three, now(), needed).unwrap();
}

#[test]
fn release_announced_to_the_second_version_is_continued() {
    let root = Root::new("upgrade-pending");
    let (manifest, hour) = large(1);
    root.open().register(&manifest, now(), PLENTY).unwrap();
    let database = Connection::open(root.0.join(DATABASE)).unwrap();
    database
        .execute_batch("DROP TABLE blocks; PRAGMA user_version = 2;")
        .unwrap();
    drop(database);
    fs::remove_dir_all(root.0.join(PENDING)).unwrap();
    let mut store = root.open();
    put(&mut store, 1, first_hour(2), part(&hour, 2)).unwrap();
    assert_eq!(missing_parts(&store), [0, 1, 3, 4, 5, 6, 7]);
}

#[test]
fn database_of_the_first_version_is_upgraded() {
    let root = Root::new("upgrade");
    Sample::new(4).install(&mut root.open()).unwrap();
    fs::remove_dir_all(root.0.join(PENDING)).unwrap();
    let database = Connection::open(root.0.join(DATABASE)).unwrap();
    database
        .execute_batch("DROP TABLE blocks; DROP TABLE pending; PRAGMA user_version = 1;")
        .unwrap();
    drop(database);
    // The map may read it before the writer starts.
    assert_eq!(root.active(), Some(4));
    let mut store = root.open();
    assert_eq!(numbers_of(&store), (4, 0, 4));
    store
        .register(&Sample::new(5).manifest, now(), PLENTY)
        .unwrap();
    assert_eq!(numbers_of(&store), (4, 5, 5));
    assert_eq!(root.active(), Some(4));
}

/// Valid frame that is not compressed, to have several blocks.
fn plain_frame(raw: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    frame.extend(u32::try_from(raw.len()).unwrap().to_le_bytes());
    let parts: Vec<_> = raw.chunks(1 << 17).collect();
    for (number, part) in parts.iter().enumerate() {
        let last = u32::from(number + 1 == parts.len());
        let header = last | u32::try_from(part.len()).unwrap() << 3;
        frame.extend(&header.to_le_bytes()[..3]);
        frame.extend(*part);
    }
    frame
}

/// Release whose first hour is stored as the given bytes.
fn with_first_hour(seq: u32, bytes: Vec<u8>) -> (Manifest, Vec<u8>) {
    let sample = Sample::new(seq);
    let mut objects = sample.manifest.objects().to_vec();
    objects[1].bytes = u32::try_from(bytes.len()).unwrap();
    objects[1].sha256 = Sha256Digest::of(&bytes);
    let release = sample.manifest.release().clone();
    (Manifest::build(release, objects).unwrap(), bytes)
}

fn large(seq: u32) -> (Manifest, Vec<u8>) {
    with_first_hour(seq, plain_frame(Hour::missing().as_bytes()))
}

fn first_hour(block: u32) -> BlockId {
    let object = ObjectId::hour(0).unwrap();
    BlockId { object, block }
}

fn part(bytes: &[u8], block: u32) -> &[u8] {
    bytes
        .chunks(BLOCK_BYTES as usize)
        .nth(block as usize)
        .unwrap()
}

fn put(store: &mut ReleaseStore, seq: u32, id: BlockId, bytes: &[u8]) -> Result<(), ReleaseError> {
    let seq = Seq::try_from(u64::from(seq)).unwrap();
    store.put_block(seq, id, Sha256Digest::of(bytes), bytes, now(), PLENTY)
}

/// Missing blocks of the first hour.
fn missing_parts(store: &ReleaseStore) -> Vec<u32> {
    let seq = store.state().unwrap().pending.unwrap();
    let missing = store.missing(seq).unwrap().missing;
    let of_hour = missing
        .into_iter()
        .find(|entry| entry.id == first_hour(0).object);
    of_hour.map_or(Vec::new(), |entry| entry.blocks)
}

#[test]
fn blocks_are_received_in_any_order() {
    let root = Root::new("blocks");
    let mut store = root.open();
    Sample::new(1).install(&mut store).unwrap();
    let (manifest, hour) = large(2);
    store.register(&manifest, now(), PLENTY).unwrap();
    assert_eq!(missing_parts(&store), [0, 1, 2, 3, 4, 5, 6, 7]);
    for (block, left) in [
        (7, &[0, 1, 2, 3, 4, 5, 6][..]),
        (0, &[1, 2, 3, 4, 5, 6]),
        (0, &[1, 2, 3, 4, 5, 6]),
        (4, &[1, 2, 3, 5, 6]),
        (6, &[1, 2, 3, 5]),
        (3, &[1, 2, 5]),
        (5, &[1, 2]),
        (2, &[1]),
        (1, &[]),
        (1, &[]),
    ] {
        put(&mut store, 2, first_hour(block), part(&hour, block)).unwrap();
        assert_eq!(missing_parts(&store), left, "{block}");
        assert_eq!(store.register(&manifest, now(), 0).unwrap().missing, {
            store.missing(manifest.release().seq).unwrap().missing
        });
    }
    // An object of one block, and nothing else has changed.
    let terrain = BlockId {
        object: ObjectId::Static,
        block: 0,
    };
    put(&mut store, 2, terrain, &Sample::new(2).terrain.bytes).unwrap();
    let missing = store.missing(manifest.release().seq).unwrap().missing;
    assert_eq!(missing.len(), HOURS as usize - 1);
    assert_eq!(numbers_of(&store), (1, 2, 2));
    assert_eq!(root.active(), Some(1));

    // A newer release starts from nothing and leaves nothing of the old one.
    let (manifest, _) = large(3);
    store.register(&manifest, now(), PLENTY).unwrap();
    assert_eq!(missing_parts(&store), [0, 1, 2, 3, 4, 5, 6, 7]);
    assert!(!root.0.join("pending/2").exists());
    // Its blocks are not counted as space that may be taken again.
    let has_no_room_for = |store: &mut ReleaseStore, seq: u32| {
        let next = Sample::new(seq).manifest;
        let needed = space_for(&next);
        let result = store.register(&next, now(), needed - 1);
        assert!(
            matches!(result, Err(ReleaseError::NoSpace { .. })),
            "{seq}: {result:?}"
        );
    };
    has_no_room_for(&mut store, 4);
    assert!(matches!(
        put(&mut store, 2, terrain, b""),
        Err(ReleaseError::Gone(_))
    ));
    assert!(matches!(
        put(&mut store, 1, terrain, b""),
        Err(ReleaseError::Complete(_))
    ));
    assert!(matches!(
        put(&mut store, 4, terrain, b""),
        Err(ReleaseError::Unknown(_))
    ));
    put(&mut store, 3, terrain, &Sample::new(3).terrain.bytes).unwrap();
    Sample::new(4).install(&mut store).unwrap();
    assert!(!root.0.join("pending/3").exists());
    has_no_room_for(&mut store, 5);
}

#[test]
fn wrong_block_is_refused_and_changes_nothing() {
    let root = Root::new("wrong-block");
    let mut store = root.open();
    let (manifest, hour) = large(1);
    store.register(&manifest, now(), PLENTY).unwrap();
    put(&mut store, 1, first_hour(1), part(&hour, 1)).unwrap();
    let seq = manifest.release().seq;
    let (first, last) = (part(&hour, 0), part(&hour, 7));

    for (id, bytes) in [
        (first_hour(0), &first[1..]),
        (first_hour(0), &[]),
        (first_hour(7), first),
        (first_hour(7), &last[1..]),
    ] {
        let result = put(&mut store, 1, id, bytes);
        assert!(matches!(result, Err(ReleaseError::BlockLength { .. })));
    }
    let absent = ObjectId::hour(HOURS).unwrap();
    for id in [
        first_hour(8),
        first_hour(u32::MAX),
        BlockId {
            object: absent,
            block: 0,
        },
    ] {
        assert!(matches!(
            put(&mut store, 1, id, first),
            Err(ReleaseError::NoBlock(_))
        ));
    }
    let digest = Sha256Digest::of(b"other");
    let result = store.put_block(seq, first_hour(0), digest, first, now(), PLENTY);
    assert!(matches!(result, Err(ReleaseError::BlockDigest(_))));
    let mut other = part(&hour, 1).to_vec();
    other[7] ^= 1;
    let result = put(&mut store, 1, first_hour(1), &other);
    assert!(matches!(result, Err(ReleaseError::BlockConflict(_))));

    let digest = Sha256Digest::of(first);
    let free = first.len() as u64 - 1;
    let result = store.put_block(seq, first_hour(0), digest, first, now(), free);
    assert!(matches!(result, Err(ReleaseError::NoSpace { .. })));
    let late = "2026-01-04T10:00:00Z".parse().unwrap();
    let result = store.put_block(seq, first_hour(0), digest, first, late, PLENTY);
    assert!(matches!(result, Err(ReleaseError::NotAdmitted(_))));
    assert_eq!(missing_parts(&store), [0, 2, 3, 4, 5, 6, 7]);
    store
        .put_block(seq, first_hour(0), digest, first, now(), free + 1)
        .unwrap();
    assert_eq!(missing_parts(&store), [2, 3, 4, 5, 6, 7]);

    // Blocks of the replaced release make room for the next one.
    let (next, _) = large(2);
    let needed = space_for(&next);
    let held = 2 * u64::from(BLOCK_BYTES);
    let result = store.register(&next, now(), needed - held - 1);
    assert!(matches!(result, Err(ReleaseError::NoSpace { .. })));
    store.register(&next, now(), needed - held).unwrap();
}

#[test]
fn bad_object_is_dropped_whole() {
    let root = Root::new("bad-object");
    let mut store = root.open();
    let (manifest, hour) = large(1);
    store.register(&manifest, now(), PLENTY).unwrap();
    let send = |store: &mut ReleaseStore, bytes: &[u8]| {
        for block in 0..7 {
            put(store, 1, first_hour(block), part(bytes, block)).unwrap();
        }
        put(store, 1, first_hour(7), part(bytes, 7))
    };
    // Every block has its digest, but the object does not.
    let mut other = hour.clone();
    other[300_000] ^= 1;
    let result = send(&mut store, &other);
    let source = ObjectError::Digest;
    assert!(
        matches!(&result, Err(ReleaseError::BadObject { source: found, .. })
            if found.to_string() == source.to_string()),
        "{result:?}"
    );
    assert_eq!(missing_parts(&store), [0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(fs::read_dir(root.0.join("pending/1")).unwrap().count(), 0);

    // A block that was damaged or lost on the disk is found in the same way.
    for damage in [
        |path: &Path| fs::write(path, b"other").unwrap(),
        |path: &Path| fs::remove_file(path).unwrap(),
    ] {
        put(&mut store, 1, first_hour(0), part(&hour, 0)).unwrap();
        damage(&root.0.join("pending/1/h000.0"));
        let result = send(&mut store, &hour);
        assert!(matches!(result, Err(ReleaseError::BadObject { .. })));
        assert_eq!(missing_parts(&store), [0, 1, 2, 3, 4, 5, 6, 7]);
    }
    send(&mut store, &hour).unwrap();
    assert!(missing_parts(&store).is_empty());

    // The manifest agrees with the bytes, but they are not one frame.
    let sample = Sample::new(2);
    let twice = [&sample.hour.bytes[..], &sample.hour.bytes].concat();
    let (manifest, bytes) = with_first_hour(2, twice);
    store.register(&manifest, now(), PLENTY).unwrap();
    let error = put(&mut store, 2, first_hour(0), &bytes).unwrap_err();
    assert!(error.to_string().contains("follow the frame"), "{error}");
    assert_eq!(missing_parts(&store), [0]);
}

#[test]
fn restart_keeps_only_whole_blocks() {
    let root = Root::new("restart");
    let mut store = root.open();
    let (manifest, hour) = large(1);
    store.register(&manifest, now(), PLENTY).unwrap();
    for block in 0..8 {
        put(&mut store, 1, first_hour(block), part(&hour, block)).unwrap();
    }
    drop(store);
    let mut store = root.open();
    assert!(missing_parts(&store).is_empty());
    drop(store);

    let file = |name: &str| root.0.join("pending/1").join(name);
    let mut changed = part(&hour, 0).to_vec();
    changed[9] ^= 1;
    fs::write(file("h000.0"), changed).unwrap();
    fs::write(file("h000.1"), &part(&hour, 1)[1..]).unwrap();
    fs::remove_file(file("h000.3")).unwrap();
    // Written, but the process has stopped before the database knew it.
    fs::write(file("h001.0"), &Sample::new(1).hour.bytes).unwrap();
    fs::write(file(".tmp-h002.0"), b"part").unwrap();
    store = root.open();
    assert_eq!(missing_parts(&store), [0, 1, 3]);
    let seq = manifest.release().seq;
    assert_eq!(store.missing(seq).unwrap().count(), 3 + HOURS as usize);
    let left: BTreeSet<String> = fs::read_dir(root.0.join("pending/1"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    let whole = ["h000.2", "h000.4", "h000.5", "h000.6", "h000.7"];
    assert_eq!(left, names(&whole));
    for block in [3, 0, 1] {
        put(&mut store, 1, first_hour(block), part(&hour, block)).unwrap();
    }
    assert!(missing_parts(&store).is_empty());
}

#[test]
fn unreadable_announcement_does_not_stop_the_node() {
    let root = Root::new("unreadable");
    Sample::new(1).install(&mut root.open()).unwrap();
    for change in [
        "UPDATE pending SET manifest = x'7b7d'",
        "UPDATE blocks SET block = 8",
        "UPDATE blocks SET object = 'other'",
    ] {
        let mut store = root.open();
        let seq = u32::try_from(store.state().unwrap().high_water).unwrap() + 1;
        let (manifest, hour) = large(seq);
        store.register(&manifest, now(), PLENTY).unwrap();
        put(&mut store, seq, first_hour(0), part(&hour, 0)).unwrap();
        store.database.execute(change, []).unwrap();
        drop(store);
        let store = root.open();
        // The number stays taken.
        assert_eq!(numbers_of(&store), (1, 0, u64::from(seq)), "{change}");
        assert!(!root.0.join(format!("pending/{seq}")).exists());
        assert!(store.received(manifest.release().seq).unwrap().is_empty());
    }
}

fn all_blocks(manifest: &Manifest) -> Vec<BlockId> {
    manifest
        .objects()
        .iter()
        .flat_map(ObjectEntry::blocks)
        .collect()
}

/// Receives blocks and tells about each of them until it is killed.
#[test]
fn child_that_receives() {
    let Some(root) = std::env::var_os("ALA_RECEIVE_ROOT") else {
        return;
    };
    let mut store = ReleaseStore::open(Path::new(&root), expected(), 120, KEEP).unwrap();
    let (manifest, hour) = large(1);
    let sample = Sample::new(1);
    let seq = manifest.release().seq;
    let missing = store.register(&manifest, now(), PLENTY).unwrap();
    for MissingBlocks { id: object, blocks } in missing.missing {
        for block in blocks {
            let id = BlockId { object, block };
            let bytes = match object {
                ObjectId::Static => &sample.terrain.bytes[..],
                _ if object == first_hour(0).object => part(&hour, block),
                ObjectId::Hour(_) => &sample.hour.bytes,
            };
            let digest = Sha256Digest::of(bytes);
            store
                .put_block(seq, id, digest, bytes, now(), PLENTY)
                .unwrap();
            println!("confirmed {id}");
        }
    }
    println!("finished");
}

#[test]
fn killed_process_loses_no_confirmed_block() {
    let root = Root::new("kill-receive");
    let (manifest, _) = large(1);
    let mut confirmed = BTreeSet::new();
    for count in [2, 5, 20, 1000] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "store::releases::tests::child_that_receives"])
            .arg("--nocapture")
            .env("ALA_RECEIVE_ROOT", &root.0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut seen = 0;
        let mut is_finished = false;
        for line in lines.map_while(Result::ok) {
            is_finished |= line.contains("finished");
            if let Some((_, name)) = line.split_once("confirmed ") {
                // Nothing is asked for twice.
                assert!(confirmed.insert(name.to_owned()), "{name}");
                seen += 1;
                if seen == count {
                    // What was told before the end of the process is still read.
                    child.kill().unwrap();
                }
            }
        }
        child.wait().unwrap();
        // A busy machine may let it finish before it is killed.
        assert!(is_finished || count < 1000);

        let store = root.open();
        let received = store.received(manifest.release().seq).unwrap();
        let received: BTreeSet<_> = received.keys().map(BlockId::to_string).collect();
        assert!(confirmed.is_subset(&received), "{confirmed:?} {received:?}");
        // The last one could be confirmed without being told about.
        assert!(received.len() <= confirmed.len() + 1);
        confirmed = received;
    }
    assert_eq!(confirmed.len(), all_blocks(&manifest).len());
}

#[test]
fn release_becomes_active_only_when_it_is_whole() {
    let root = Root::new("commit");
    let mut store = root.open();
    let one = Sample::new(1);
    assert!(matches!(
        one.commit(&mut store),
        Err(ReleaseError::Unknown(_))
    ));
    store.register(&one.manifest, now(), PLENTY).unwrap();
    assert!(matches!(
        one.commit(&mut store),
        Err(ReleaseError::Incomplete(_))
    ));
    assert_eq!(root.active(), None);
    one.send(&mut store);
    let seq = one.manifest.release().seq;
    let result = store.commit(seq, Sha256Digest::of(b"other"), now());
    assert!(matches!(result, Err(ReleaseError::Conflict(_))));
    let late = "2026-01-04T10:00:00Z".parse().unwrap();
    let result = store.commit(seq, one.manifest.sha256(), late);
    assert!(matches!(result, Err(ReleaseError::NotAdmitted(_))));
    assert_eq!(numbers_of(&store), (0, 1, 1));

    assert_eq!(one.commit(&mut store).unwrap(), Installed::New);
    assert_eq!(root.active(), Some(1));
    let active = ReleaseReader::new(&root.0).active().unwrap().unwrap();
    assert_eq!(active.manifest().body(), one.manifest.body());
    assert_eq!(numbers(&active).unwrap(), [1.0].into());
    assert!(!root.0.join("pending/1").exists());
    // The answer was lost, also a restart is not noticed.
    assert_eq!(one.commit(&mut store).unwrap(), Installed::Unchanged);
    drop(store);
    let mut store = root.open();
    assert_eq!(one.commit(&mut store).unwrap(), Installed::Unchanged);
    let result = store.commit(seq, Sha256Digest::of(b"other"), now());
    assert!(matches!(result, Err(ReleaseError::Conflict(_))));
    assert_eq!(numbers_of(&store), (1, 0, 1));

    // A late commit does not bring an old release back.
    for seq in [2, 3] {
        let sample = Sample::new(seq);
        sample.send(&mut store);
        sample.commit(&mut store).unwrap();
    }
    assert!(matches!(one.commit(&mut store), Err(ReleaseError::Gone(_))));
    let result = Sample::new(2).commit(&mut store);
    assert!(matches!(result, Err(ReleaseError::Superseded(_))));
    assert_eq!(root.active(), Some(3));
    assert_eq!(root.names(), names(&["2", "3"]));
}

#[test]
fn refused_commit_keeps_the_active_release() {
    let root = Root::new("refused-commit");
    let mut store = root.open();
    Sample::new(1).install(&mut store).unwrap();

    // Damaged on the disk after it was confirmed: only this object is sent again.
    let two = Sample::new(2);
    two.send(&mut store);
    fs::write(root.0.join("pending/2/h010.0"), b"other").unwrap();
    assert!(matches!(
        two.commit(&mut store),
        Err(ReleaseError::Incomplete(_))
    ));
    assert_eq!(numbers_of(&store), (1, 2, 2));
    assert_eq!(root.names(), names(&["1"]));
    let missing = store.missing(two.manifest.release().seq).unwrap();
    assert_eq!(missing.missing.len(), 1);
    assert_eq!(missing.missing[0].id, ObjectId::hour(10).unwrap());
    two.send(&mut store);
    two.commit(&mut store).unwrap();
    assert_eq!(root.active(), Some(2));

    // Every object is good, but they contradict the mode of the release.
    let at = crate::geo::Cell::new(234, 234).unwrap();
    let unmarked = |hour: &mut Hour| hour.set(HourField::Flags, at, Some(0.0)).unwrap();
    let three = Sample::with(3, |_| {}, unmarked);
    three.send(&mut store);
    let error = three.commit(&mut store).unwrap_err();
    assert!(matches!(
        error,
        ReleaseError::Invalid(VerifyError::Inconsistent { .. })
    ));
    assert_eq!(numbers_of(&store), (2, 3, 3));
    assert_eq!(root.active(), Some(2));
    // The next one is not disturbed.
    let four = Sample::new(4);
    four.send(&mut store);
    four.commit(&mut store).unwrap();
    assert_eq!(root.names(), names(&["2", "4"]));
}

#[test]
fn damaged_active_release_gives_way_to_an_earlier_one() {
    let root = Root::new("fall-back");
    let mut store = root.open();
    let active = |store: &mut ReleaseStore| {
        let found = store.check_active().unwrap();
        let seq = found.manifest.map(|manifest| manifest.release().seq.get());
        (seq, found.damage.map(|damage| damage.to_string()))
    };
    assert_eq!(active(&mut store), (None, None));
    Sample::new(1).install(&mut store).unwrap();
    assert_eq!(active(&mut store), (Some(1), None));
    Sample::new(2).install(&mut store).unwrap();
    store
        .register(&Sample::new(5).manifest, now(), PLENTY)
        .unwrap();
    fs::write(root.path("2/h071.zst"), b"other").unwrap();
    let (seq, damage) = active(&mut store);
    assert_eq!(seq, Some(1));
    assert!(damage.unwrap().starts_with("release 2 is damaged"));
    assert_eq!(root.active(), Some(1));
    assert_eq!(root.names(), names(&["1"]));
    // The number is not free again, and what is being received stays.
    assert_eq!(numbers_of(&store), (1, 5, 5));
    let two = Seq::try_from(2).unwrap();
    assert!(matches!(store.missing(two), Err(ReleaseError::Gone(_))));
    assert_eq!(active(&mut store), (Some(1), None));

    // There is nothing to go back to, so the damage stays visible.
    fs::remove_dir_all(root.path("1")).unwrap();
    store.check_active().unwrap_err();
    assert!(matches!(
        ReleaseReader::new(&root.0).active(),
        Err(ReleaseError::Damaged { .. })
    ));
    Sample::new(6).install(&mut store).unwrap();
    assert_eq!(active(&mut store), (Some(6), None));
}

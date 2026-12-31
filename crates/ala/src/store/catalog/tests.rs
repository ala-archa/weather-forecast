use std::path::PathBuf;

use super::*;
use crate::domain::{Access, HeightCorrection, Level, SourceUnit, SurfaceNode};

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir();
        let dir = base.join(format!("ala-catalog-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn open(&self) -> Catalog {
        Catalog::open(&self.0, Mode::Shadow).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn at(text: &str) -> UtcInstant {
    format!("2026-12-29T{text}Z").parse().unwrap()
}

fn second(text: &str) -> UtcSecond {
    at(text).second()
}

fn hour(text: &str) -> UtcHour {
    UtcHour::floor(second(&format!("{text}:00:00")))
}

fn surface(height: f64) -> Geometry {
    let node = |index| SurfaceNode {
        index,
        lat: 42.5,
        lon: 74.0 + f64::from(index) / 4.0,
        surface_m: Some(height),
    };
    Geometry::new(vec![node(1), node(2)], HeightCorrection::None).unwrap()
}

/// Temperature of the 00 UTC run at 06 UTC, all times of its arrival are the same.
fn field(geometry: &Geometry, contents: &str, time: &str) -> FieldRecord {
    FieldRecord {
        key: FieldKey {
            source: "icon13".parse().unwrap(),
            access: Access::NativeGrib,
            grid: "a27b8de6-18c4-11e4-820a-b5b098c6a5c0".to_owned(),
            place: geometry.place(),
            run: second("00:00:00"),
            member: None,
            variable: "T_2M".to_owned(),
            level: Level::AboveGroundM(2),
            timing: Timing::Instant(second("06:00:00")),
        },
        geometry: geometry.id(),
        unit: SourceUnit::Kelvin,
        model_version: None,
        parser: "grib-1".to_owned(),
        uri: "https://example.org/t".to_owned(),
        published_at: None,
        first_seen: at(time),
        received_at: at(time),
        decoded_at: at(time),
        sha256: Sha256Digest::of(contents.as_bytes()),
        bytes: contents.len() as u64,
        rejection: None,
    }
}

fn admit(catalog: &mut Catalog, record: &FieldRecord) -> Admission {
    let now = record.decoded_at;
    let records = std::slice::from_ref(record);
    let admissions = catalog.admit(Origin::Live, records, || Some(now)).unwrap();
    assert_eq!(admissions.len(), 1);
    admissions[0]
}

fn known(catalog: &Catalog, cutoff: &str) -> Vec<Available> {
    let runs = (second("00:00:00"), second("23:00:00"));
    let source = "icon13".parse().unwrap();
    catalog.known_at(hour(cutoff), &source, runs).unwrap()
}

#[test]
fn a_repeat_changes_nothing_and_other_contents_are_a_new_revision() {
    let root = Root::new("revisions");
    let mut catalog = root.open();
    let low = surface(3205.0);
    catalog.put_geometry(&low).unwrap();
    let first = field(&low, "a", "03:00:00.25");
    assert_eq!(admit(&mut catalog, &first), Admission::New(1));
    drop(catalog);

    // The same contents again, even after a restart and from a mirror.
    let mut catalog = root.open();
    let mut again = field(&low, "a", "03:30:00");
    again.uri = "https://mirror.example.org/t".to_owned();
    again.published_at = Some(at("02:50:00"));
    assert_eq!(admit(&mut catalog, &again), Admission::Repeated(1));
    let second = field(&low, "b", "04:30:00");
    assert_eq!(admit(&mut catalog, &second), Admission::New(2));
    // A late copy of the first one does not undo the correction.
    let late = field(&low, "a", "04:40:00");
    assert_eq!(admit(&mut catalog, &late), Admission::Repeated(1));

    catalog.close(hour("05")).unwrap();
    let revision = |record: &FieldRecord, revision| Available {
        record: record.clone(),
        revision,
        ready_at: record.decoded_at,
    };
    assert_eq!(known(&catalog, "03"), []);
    assert_eq!(known(&catalog, "04"), [revision(&first, 1)]);
    assert_eq!(known(&catalog, "05"), [revision(&second, 2)]);
}

#[test]
fn everything_that_changes_the_meaning_is_a_new_revision() {
    let root = Root::new("meaning");
    let mut catalog = root.open();
    let (low, high) = (surface(3205.0), surface(3249.0));
    catalog.put_geometry(&low).unwrap();
    catalog.put_geometry(&high).unwrap();
    let first = field(&low, "a", "03:00:00");
    admit(&mut catalog, &first);
    let mut changed = vec![first; 5];
    changed[0].geometry = high.id();
    changed[1].unit = SourceUnit::MetrePerSecond;
    changed[2].model_version = Some("2.6".to_owned());
    changed[3].parser = "grib-2".to_owned();
    changed[4].rejection = Some("a node is missing".to_owned());
    for (record, revision) in changed.iter().zip(2..) {
        assert_eq!(admit(&mut catalog, record), Admission::New(revision));
        assert_eq!(admit(&mut catalog, record), Admission::Repeated(revision));
    }
    catalog.close(hour("04")).unwrap();
    // The last one is rejected and still hides the good ones before it.
    let found = known(&catalog, "04");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].record, changed[4]);
}

#[test]
fn every_part_of_the_key_makes_another_field() {
    let root = Root::new("key");
    let mut catalog = root.open();
    let low = surface(3205.0);
    let place = |lon| {
        let node = SurfaceNode {
            index: 1,
            lat: 42.5,
            lon,
            surface_m: None,
        };
        Geometry::new(vec![node], HeightCorrection::Unknown).unwrap()
    };
    let other = place(74.0);
    catalog.put_geometry(&low).unwrap();
    catalog.put_geometry(&other).unwrap();
    let first = field(&low, "a", "03:00:00");
    let period = |start, statistic| {
        let interval = Interval::new(second(start), second("06:00:00")).unwrap();
        Timing::Over(interval, statistic)
    };
    let changes: [&dyn Fn(&mut FieldRecord); 15] = [
        &|_| {},
        &|one| one.key.access = Access::SingleRunApi,
        &|one| one.key.access = Access::PreviousRunsApi,
        &|one| one.key.grid = "other".to_owned(),
        &|one| (one.key.place, one.geometry) = (other.place(), other.id()),
        &|one| one.key.run = second("01:00:00"),
        &|one| one.key.member = Some(0),
        &|one| one.key.member = Some(1),
        &|one| one.key.variable = "PS".to_owned(),
        &|one| one.key.level = Level::Surface,
        &|one| one.key.level = Level::PressureHpa(2),
        &|one| one.key.timing = Timing::Instant(second("07:00:00")),
        &|one| one.key.timing = period("05:00:00", Statistic::Sum),
        &|one| one.key.timing = period("05:00:00", Statistic::Max),
        &|one| one.key.timing = period("03:00:00", Statistic::Sum),
    ];
    let mut records: Vec<_> = changes
        .iter()
        .map(|change| {
            let mut one = first.clone();
            change(&mut one);
            one
        })
        .collect();
    let mut elsewhere = first.clone();
    elsewhere.key.source = "ifs025".parse().unwrap();
    records.push(elsewhere);
    for expected in [Admission::New(1), Admission::Repeated(1)] {
        let now = || Some(at("03:00:00"));
        let admissions = catalog.admit(Origin::Live, &records, now).unwrap();
        assert_eq!(admissions, [expected; 16]);
    }
    catalog.close(hour("03")).unwrap();
    let found = known(&catalog, "03");
    assert_eq!(found.len(), 15);
    // Every description comes back as it was, only the other source is not asked for.
    for record in &records[..15] {
        assert!(found.iter().any(|one| one.record == *record), "{record:?}");
    }
    let source = "icon13".parse().unwrap();
    let count = |first, last| {
        let runs = (second(first), second(last));
        catalog.known_at(hour("03"), &source, runs).unwrap().len()
    };
    assert_eq!(count("00:00:00", "00:00:00"), 14);
    assert_eq!(count("00:00:01", "01:00:00"), 1);
}

#[test]
fn closed_cutoff_never_changes() {
    let root = Root::new("cutoff");
    let mut catalog = root.open();
    let low = surface(3205.0);
    catalog.put_geometry(&low).unwrap();
    // Exactly at the cutoff and a nanosecond later.
    admit(&mut catalog, &field(&low, "a", "04:00:00"));
    admit(&mut catalog, &field(&low, "b", "04:00:00.000000001"));
    let source = "icon13".parse().unwrap();
    let runs = (second("00:00:00"), second("01:00:00"));
    let early = catalog.known_at(hour("04"), &source, runs);
    assert!(matches!(early, Err(CatalogError::CutoffOpen(_))));
    catalog.close(hour("05")).unwrap();
    let revisions = |catalog: &Catalog, cutoff| {
        let found = known(catalog, cutoff);
        found.iter().map(|one| one.revision).collect::<Vec<_>>()
    };
    assert_eq!(revisions(&catalog, "04"), [1]);
    assert_eq!(revisions(&catalog, "05"), [2]);

    // Neither a clock that shows less nor an earlier cutoff opens a closed hour.
    catalog.close(hour("04")).unwrap();
    drop(catalog);
    let mut catalog = root.open();
    admit(&mut catalog, &field(&low, "c", "04:30:00"));
    assert_eq!(revisions(&catalog, "05"), [2]);
    catalog.close(hour("07")).unwrap();
    let found = known(&catalog, "07");
    assert_eq!(found[0].ready_at, at("05:00:00.000000001"));
    assert_eq!(found[0].record.received_at, at("04:30:00"));

    // The readiness never goes back, even inside of an open hour.
    admit(&mut catalog, &field(&low, "d", "08:30:00"));
    admit(&mut catalog, &field(&low, "e", "08:10:00"));
    catalog.close(hour("09")).unwrap();
    let last = &known(&catalog, "09")[0];
    assert_eq!((last.revision, last.ready_at), (5, at("08:30:00")));
}

#[test]
fn time_of_readiness_is_not_before_the_record_is_kept() {
    let root = Root::new("ready");
    let mut catalog = root.open();
    let low = surface(3205.0);
    catalog.put_geometry(&low).unwrap();
    let mut record = field(&low, "a", "03:00:00");
    record.received_at = at("03:00:01");
    record.decoded_at = at("03:00:02");
    let now = || Some(at("03:00:03"));
    catalog
        .admit(Origin::Live, std::slice::from_ref(&record), now)
        .unwrap();
    catalog.close(hour("04")).unwrap();
    let found = known(&catalog, "04");
    assert_eq!(found[0].record, record);
    assert_eq!(found[0].ready_at, at("03:00:03"));
}

/// T06: heights of 3205 and 3249 m under the same name, a usual new run, other ways to
/// the same model.
#[test]
fn another_surface_or_product_starts_a_new_series() {
    let root = Root::new("series");
    let mut catalog = root.open();
    let (low, high) = (surface(3205.0), surface(3249.0));
    let run = |geometry: &Geometry, start: &str, access| {
        let mut one = field(geometry, "a", "12:00:00");
        one.key.run = second(start);
        one.key.access = access;
        one.key.timing = Timing::Instant(second("12:00:00"));
        one
    };
    let records = [
        run(&low, "00:00:00", Access::NativeGrib),
        run(&low, "06:00:00", Access::NativeGrib),
        run(&high, "12:00:00", Access::NativeGrib),
        run(&low, "00:00:00", Access::PreviousRunsApi),
        run(&low, "00:00:00", Access::SingleRunApi),
    ];
    for geometry in [&low, &high, &low] {
        catalog.put_geometry(geometry).unwrap();
    }
    let now = || Some(at("12:00:00"));
    let admissions = catalog.admit(Origin::Live, &records, now).unwrap();
    // Nothing replaces anything.
    assert_eq!(admissions, [Admission::New(1); 5]);
    catalog.close(hour("12")).unwrap();
    let found = known(&catalog, "12");
    let series = |record: &FieldRecord| {
        let kept = found.iter().find(|one| one.record == *record).unwrap();
        kept.record.series()
    };
    let [usual, next, raised, previous, single] = records.each_ref().map(series);
    assert_eq!(usual, next);
    let different = [&usual, &raised, &previous, &single];
    for (index, one) in different.iter().enumerate() {
        assert!(different[..index].iter().all(|other| other != one));
    }
    // A new version of the grid with the same nodes is another series too.
    let mut other = records[0].clone();
    other.key.grid = "other".to_owned();
    assert_ne!(other.series(), usual);

    assert_eq!(catalog.geometry(usual.geometry).unwrap(), low);
    assert_eq!(catalog.geometry(raised.geometry).unwrap(), high);
}

#[test]
fn last_geometry_is_that_of_the_same_grid_and_code() {
    let root = Root::new("last-geometry");
    let mut catalog = root.open();
    let (low, high) = (surface(3205.0), surface(3249.0));
    let last = |catalog: &Catalog, source: &str, grid: &str, parser: &str| {
        let source = source.parse().unwrap();
        catalog.last_geometry(&source, grid, parser).unwrap()
    };
    let first = field(&low, "a", "12:00:00");
    let grid = first.key.grid.clone();
    assert_eq!(last(&catalog, "icon13", &grid, "grib-1"), None);
    // The later run comes first.
    for (geometry, start) in [(&high, "06:00:00"), (&low, "00:00:00")] {
        let mut one = field(geometry, "a", "12:00:00");
        one.key.run = second(start);
        catalog.put_geometry(geometry).unwrap();
        admit(&mut catalog, &one);
    }
    assert_eq!(last(&catalog, "icon13", &grid, "grib-1"), Some(high));
    for (source, grid, parser) in [
        ("icon13", "other", "grib-1"),
        ("icon13", &grid, "grib-2"),
        ("gfs025", &grid, "grib-1"),
    ] {
        assert_eq!(last(&catalog, source, grid, parser), None);
    }
}

#[test]
fn a_corrected_surface_of_the_same_run_replaces_the_former_one() {
    let root = Root::new("surface");
    let mut catalog = root.open();
    let (low, high) = (surface(3205.0), surface(3249.0));
    catalog.put_geometry(&low).unwrap();
    catalog.put_geometry(&high).unwrap();
    admit(&mut catalog, &field(&low, "a", "03:00:00"));
    let corrected = field(&high, "a", "03:10:00");
    assert_eq!(admit(&mut catalog, &corrected), Admission::New(2));
    catalog.close(hour("04")).unwrap();
    let found = known(&catalog, "04");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].record.geometry, high.id());
}

#[test]
fn a_wrong_description_stops_the_whole_batch() {
    let root = Root::new("wrong");
    let mut catalog = root.open();
    let low = surface(3205.0);
    let good = field(&low, "a", "03:00:00");
    let now = || Some(at("03:00:00"));
    let unknown = catalog.admit(Origin::Live, std::slice::from_ref(&good), now);
    assert!(matches!(unknown, Err(CatalogError::UnknownGeometry(id)) if id == low.id()));
    catalog.put_geometry(&low).unwrap();
    let changes: [fn(&mut FieldRecord); 10] = [
        |one| one.key.grid = String::new(),
        |one| one.key.variable = "T 2M".to_owned(),
        |one| one.parser = String::new(),
        |one| one.key.run = second("03:00:01"),
        // A response may start with the hours of the day before the run.
        |one| one.key.timing = Timing::Instant("2026-12-28T23:00:00Z".parse().unwrap()),
        |one| {
            let day = Interval::ending_at(second("06:00:00"), 86_400).unwrap();
            one.key.timing = Timing::Over(day, Statistic::Sum);
        },
        |one| one.first_seen = at("03:00:01"),
        |one| one.received_at = at("03:00:01"),
        |one| one.decoded_at = at("03:00:01"),
        |one| one.key.place = Sha256Digest::of(b"other"),
    ];
    for change in changes {
        let mut bad = field(&low, "b", "03:00:00");
        change(&mut bad);
        let refused = catalog.admit(Origin::Live, &[good.clone(), bad.clone()], now);
        assert!(matches!(refused, Err(CatalogError::Field(_))), "{bad:?}");
    }
    let refused = catalog.admit(Origin::Live, std::slice::from_ref(&good), || None);
    assert!(matches!(refused, Err(CatalogError::Clock)));
    let refused = catalog.admit(Origin::Demo, std::slice::from_ref(&good), now);
    assert!(matches!(refused, Err(CatalogError::WrongOrigin(..))));
    catalog.close(hour("03")).unwrap();
    assert_eq!(known(&catalog, "03"), []);
}

#[test]
fn a_damaged_or_newer_database_is_refused() {
    let root = Root::new("damaged");
    let catalog = root.open();
    let (low, high) = (surface(3205.0), surface(3249.0));
    catalog.put_geometry(&low).unwrap();
    let missing = catalog.geometry(high.id());
    assert!(matches!(missing, Err(CatalogError::UnknownGeometry(_))));
    let contents = coded(&high).unwrap();
    catalog
        .database
        .execute("UPDATE geometries SET contents = ?1", [contents])
        .unwrap();
    let damaged = catalog.geometry(low.id());
    assert!(matches!(damaged, Err(CatalogError::DatabaseValue(_))));
    catalog
        .database
        .pragma_update(None, "user_version", 100)
        .unwrap();
    drop(catalog);
    let newer = Catalog::open(&root.0, Mode::Shadow);
    assert!(matches!(newer, Err(CatalogError::DatabaseVersion(100))));
}

#[test]
fn a_cutoff_waits_for_the_fields_that_are_being_kept() {
    let root = Root::new("threads");
    let mut catalog = root.open();
    let low = surface(3205.0);
    catalog.put_geometry(&low).unwrap();
    let other = root.open();
    other.database.busy_timeout(Duration::ZERO).unwrap();
    let record = field(&low, "a", "03:59:59");
    let records = std::slice::from_ref(&record);
    catalog
        .admit(Origin::Live, records, || {
            assert!(other.close(hour("04")).is_err());
            Some(at("03:59:59"))
        })
        .unwrap();
    other.close(hour("04")).unwrap();
    assert_eq!(known(&other, "04").len(), 1);
}

//! Values of the ensemble for the outings: J02 and J03 of the addendum about whole outings.

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::PathBuf;

use ala::core::{Chances, EventLimits, Loss, MEMBERS, NoPart, Outing, Votes, Window};
use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Interval, Level, Mode, Origin,
    PhysicalKey, Sha256Digest, SourceUnit, Statistic, SurfaceNode, Timing, UtcHour, UtcInstant,
    UtcOffset, UtcSecond,
};
use ala::ingest::{
    Absence, Difference, Excerpt, IFS_ENSEMBLE, IFS_GRID, OutingError, OutingInputs,
    OutingQuantity, Role, Row,
};
use ala::store::{Admission, Available, Catalog, ForecastKey, ForecastLog, SnapshotStore};

mod common;

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

/// Those of the specification and of its archive.
const LIMITS: EventLimits = EventLimits {
    min_gust_ms: 15.0,
    max_cold_c: -10.0,
    min_water_mm: 1.0,
};
const RUN: &str = "2026-11-16T00:00:00Z";
const CONTROL: &str = "ifs025";
const NODE: u32 = 2;
const LAST_LEAD_H: i64 = 90;

fn cutoff() -> UtcHour {
    "2026-11-16T12:00:00Z".parse().unwrap()
}

fn hour(lead_h: i64) -> UtcSecond {
    let run: UtcSecond = RUN.parse().unwrap();
    run.checked_add(lead_h * 3600).unwrap()
}

fn at(lead_h: i64) -> Timing {
    Timing::Instant(hour(lead_h))
}

fn hours(start_h: i64, end_h: i64) -> Interval {
    Interval::new(hour(start_h), hour(end_h)).unwrap()
}

fn largest(start_h: i64, end_h: i64) -> Timing {
    Timing::Over(hours(start_h, end_h), Statistic::Max)
}

fn total(end_h: i64) -> Timing {
    Timing::Over(hours(0, end_h), Statistic::Sum)
}

fn geometry(height: f64) -> Geometry {
    let node = |index| SurfaceNode {
        index,
        lat: 42.5,
        lon: 74.0 + f64::from(index) / 4.0,
        surface_m: Some(height),
    };
    Geometry::new(vec![node(1), node(NODE)], HeightCorrection::None).unwrap()
}

struct Stand {
    dir: PathBuf,
    store: SnapshotStore,
    geometry: Geometry,
}

impl Stand {
    fn new(test: &str) -> Self {
        let dir = common::fresh_dir(&format!("outing-{test}"));
        let store = SnapshotStore::open(&dir, Mode::Shadow).unwrap();
        let geometry = geometry(3205.0);
        Self {
            dir,
            store,
            geometry,
        }
    }

    /// The node before ours has another value, so they cannot be mixed up.
    fn keep(&self, value: Option<f32>) -> (Sha256Digest, u64) {
        let excerpt = Excerpt::new(0.000_01, vec![Some(0.5), value]).unwrap();
        let contents = excerpt.encode().unwrap();
        let digest = self.store.put_object(&contents).unwrap();
        (digest, contents.len() as u64)
    }

    fn field(&self, member: Option<u16>, variable: &str, timing: Timing) -> Available {
        let number = member.unwrap_or(0);
        let (level, unit, value) = match (variable, timing) {
            ("2t", _) => (
                Level::AboveGroundM(2),
                SourceUnit::Kelvin,
                250.0 + f32::from(number),
            ),
            ("tp", Timing::Over(interval, _)) => {
                // A millimetre in an hour.
                let hours = u16::try_from(interval.duration_s() / 3600).unwrap();
                (
                    Level::Surface,
                    SourceUnit::MetreOfWater,
                    f32::from(hours) / 1000.0,
                )
            }
            _ => (
                Level::AboveGroundM(10),
                SourceUnit::MetrePerSecond,
                f32::from(number),
            ),
        };
        let (sha256, bytes) = self.keep(Some(value));
        let time: UtcInstant = "2026-11-16T08:00:00Z".parse().unwrap();
        let source = if member.is_some() {
            IFS_ENSEMBLE
        } else {
            CONTROL
        };
        Available {
            record: FieldRecord {
                key: FieldKey {
                    source: source.parse().unwrap(),
                    access: Access::NativeGrib,
                    grid: IFS_GRID.to_owned(),
                    place: self.geometry.place(),
                    run: hour(0),
                    member,
                    variable: variable.to_owned(),
                    level,
                    timing,
                },
                geometry: self.geometry.id(),
                unit,
                model_version: None,
                parser: "ifs-ens-1".to_owned(),
                uri: "https://example.org/t".to_owned(),
                published_at: None,
                first_seen: time,
                received_at: time,
                decoded_at: time,
                sha256,
                bytes,
                rejection: None,
            },
            revision: 1,
            ready_at: time,
        }
    }

    fn fields_of(&self, member: Option<u16>) -> Vec<Available> {
        let mut all = Vec::new();
        for lead_h in (3..=LAST_LEAD_H).step_by(3) {
            for (variable, timing) in [
                ("2t", at(lead_h)),
                ("10fg", largest(lead_h - 3, lead_h)),
                ("tp", total(lead_h)),
            ] {
                all.push(self.field(member, variable, timing));
            }
        }
        all
    }

    /// 50 members and the deterministic run. All gusts are maxima of three hours, which
    /// the real files do not have so early.
    fn whole(&self) -> Vec<Available> {
        let members = (1..MEMBERS).map(|member| Some(u16::from(member)));
        members
            .chain([None])
            .flat_map(|member| self.fields_of(member))
            .collect()
    }

    fn try_read(&self, known: &[Available]) -> Result<OutingInputs, OutingError> {
        let place = (&self.geometry, NODE);
        OutingInputs::read(known, (cutoff(), BISHKEK), hour(0), place, &self.store)
    }

    fn read(&self, known: &[Available]) -> OutingInputs {
        self.try_read(known).unwrap()
    }
}

fn outing(inputs: &OutingInputs, days: u32, hours: u32) -> Outing {
    let window = Window::after(cutoff(), BISHKEK, days, 6, hours).unwrap();
    Outing::new(window, &inputs.id, &inputs.samples())
}

fn row(inputs: &OutingInputs, member: u8, quantity: OutingQuantity, timing: Timing) -> &Row {
    let is_it =
        |row: &&Row| (row.member, row.quantity, row.key.field.timing) == (member, quantity, timing);
    let mut found = inputs.rows.iter().filter(is_it);
    let row = found.next().unwrap();
    assert!(found.next().is_none());
    row
}

fn reason(
    inputs: &OutingInputs,
    member: u8,
    quantity: OutingQuantity,
    timing: Timing,
) -> Option<Absence> {
    row(inputs, member, quantity, timing).found.clone().err()
}

fn find<'a>(
    known: &'a mut [Available],
    member: Option<u16>,
    variable: &str,
    timing: Timing,
) -> &'a mut Available {
    let is_it = |one: &&mut Available| {
        let key = &one.record.key;
        (key.member, key.variable.as_str(), key.timing) == (member, variable, timing)
    };
    known.iter_mut().find(is_it).unwrap()
}

#[test]
fn control_and_fifty_members_give_all_days_with_the_reserve() {
    let stand = Stand::new("whole");
    let mut known = stand.whole();
    let inputs = stand.read(&known);
    assert!(inputs.rows.iter().all(|row| row.found.is_ok()));
    for days in 1..=3 {
        assert!(outing(&inputs, days, 12).has_all());
    }
    for days in 1..=2 {
        assert!(outing(&inputs, days, 18).has_all());
    }

    // The numbers of the specification: an amount counts once although it has two bounds.
    let targets = |is_reserve: bool| {
        let ours = inputs.supports.iter();
        let ours = ours.filter(|one| one.is_reserve == is_reserve && one.role != Role::AccStart);
        ours.count() * usize::from(MEMBERS)
    };
    assert_eq!((targets(false), targets(true)), (1989, 612));
    // 19 moments, 16 periods and 19 sums, each bound is there once.
    assert_eq!(inputs.rows.len(), 54 * usize::from(MEMBERS));
    let keys: HashSet<&PhysicalKey> = inputs.rows.iter().map(|row| &row.key).collect();
    assert_eq!(keys.len(), inputs.rows.len());

    let bounds: Vec<_> = inputs
        .supports
        .iter()
        .filter(|one| one.days == 1 && one.timing == total(36))
        .map(|one| (one.role, one.is_reserve, one.target))
        .collect();
    let amount = |start_h, end_h| Timing::Over(hours(start_h, end_h), Statistic::Sum);
    assert_eq!(
        bounds,
        [
            (Role::AccEnd, false, amount(33, 36)),
            (Role::AccStart, true, amount(36, 39)),
        ]
    );
    for support in &inputs.supports {
        let members: Vec<u8> = inputs.rows_of(support).map(|row| row.member).collect();
        assert_eq!(members, (0..MEMBERS).collect::<Vec<_>>());
    }

    // The source keeps its own value next to ours.
    let coldest = row(&inputs, 1, OutingQuantity::Temperature, at(36));
    let coldest = coldest.found.as_ref().unwrap();
    assert_eq!(coldest.original.to_bits(), 251.0_f32.to_bits());
    assert!((coldest.value + 22.15).abs() < 1e-9);
    let sum = row(&inputs, 1, OutingQuantity::Water, total(36))
        .found
        .as_ref();
    let sum = sum.unwrap();
    assert!((sum.value - 36.0).abs() < 1e-5 && (sum.error - 0.01).abs() < 1e-9);
    let part = inputs.water(50, hours(33, 36)).unwrap();
    assert!((part.amount - 3.0).abs() < 1e-5);

    let order: Vec<_> = known.iter().rev().cloned().collect();
    assert_eq!(stand.read(&order), inputs);
    known.rotate_left(777);
    assert!(outing(&stand.read(&known), 1, 12).has_all());
}

#[test]
fn run_has_one_control() {
    let stand = Stand::new("control");
    let mut known = stand.whole();
    let source = |inputs: &OutingInputs| -> BTreeSet<(String, Option<u16>)> {
        let ours = inputs.rows.iter().filter(|row| row.member == 0);
        ours.map(|row| (row.key.field.source.to_string(), row.key.field.member))
            .collect()
    };
    let deterministic = BTreeSet::from([(CONTROL.to_owned(), None)]);
    assert_eq!(source(&stand.read(&known)), deterministic);
    // That of another run says nothing about this one.
    let mut other = stand.field(Some(0), "2t", at(36));
    other.record.key.run = hour(-24);
    known.push(other);
    assert_eq!(source(&stand.read(&known)), deterministic);

    // The files have a control of their own, the other run is not a second one.
    known.extend(stand.fields_of(Some(0)));
    let own = BTreeSet::from([(IFS_ENSEMBLE.to_owned(), Some(0))]);
    let inputs = stand.read(&known);
    assert_eq!(source(&inputs), own);
    assert_eq!(inputs.rows.len(), 54 * usize::from(MEMBERS));
    assert!(outing(&inputs, 1, 12).has_all());

    // It does not help out either where the own control has nothing.
    known.retain(|one| {
        let key = &one.record.key;
        (key.member, key.timing) != (Some(0), at(36))
    });
    let inputs = stand.read(&known);
    let lost = reason(&inputs, 0, OutingQuantity::Temperature, at(36));
    assert_eq!(lost, Some(Absence::Missing));
    let outing = outing(&inputs, 1, 12);
    assert_eq!(outing.temperature, Err(vec![Loss::Absent(0, hour(36))]));
    assert!(outing.gust.is_ok() && outing.water.is_ok());
}

#[test]
fn wrong_members_are_refused() {
    let stand = Stand::new("members");
    let whole = stand.whole();
    let refused = |known: &[Available], expected: &[(u8, Absence)]| {
        let inputs = stand.read(known);
        let ours = inputs.rows.iter();
        let absent: Vec<_> = ours
            .filter_map(|row| Some((row.member, row.found.clone().err()?)))
            .collect();
        assert_eq!(absent, expected);
        let third = outing(&inputs, 3, 12);
        assert!(third.temperature.is_err() && third.gust.is_ok() && third.water.is_ok());
        assert!(outing(&inputs, 1, 12).has_all());
    };

    // Still 51 temperatures at the last lead: one member is lost, another comes twice.
    let mut known = whole.clone();
    find(&mut known, Some(10), "2t", at(84)).record.key.member = Some(9);
    refused(&known, &[(9, Absence::Conflict), (10, Absence::Missing)]);
    let mut known = whole.clone();
    known.push(stand.field(None, "2t", at(84)));
    refused(&known, &[(0, Absence::Conflict)]);

    let mut known = whole.clone();
    let one = find(&mut known, Some(7), "2t", at(84));
    one.record.key.grid = "0p4-beta".to_owned();
    refused(&known, &[(7, Absence::Incompatible(Difference::Grid))]);
    let mut known = whole.clone();
    let one = find(&mut known, Some(7), "2t", at(84));
    one.record.geometry = geometry(3249.0).id();
    refused(&known, &[(7, Absence::Incompatible(Difference::Surface))]);
    let mut known = whole.clone();
    find(&mut known, Some(7), "2t", at(84)).record.key.run = hour(12);
    refused(&known, &[(7, Absence::Incompatible(Difference::Run))]);
    let mut known = whole.clone();
    find(&mut known, None, "2t", at(84)).record.key.access = Access::SingleRunApi;
    refused(&known, &[(0, Absence::Incompatible(Difference::Access))]);

    // Nobody knows whether this is the control.
    for (source, member) in [
        (IFS_ENSEMBLE, None),
        (IFS_ENSEMBLE, Some(51)),
        (CONTROL, Some(0)),
    ] {
        let mut known = whole.clone();
        let one = find(&mut known, Some(7), "2t", at(84));
        one.record.key.source = source.parse().unwrap();
        one.record.key.member = member;
        let error = stand.try_read(&known).unwrap_err();
        assert!(matches!(error, OutingError::UnknownMember(_, found) if found == member));
    }
    let place = (&stand.geometry, 3);
    let error = OutingInputs::read(&whole, (cutoff(), BISHKEK), hour(0), place, &stand.store);
    assert!(matches!(error, Err(OutingError::UnknownNode(3))));
}

#[test]
fn wind_needs_the_native_maximum_of_the_whole_block() {
    let stand = Stand::new("wind");
    let mut known = stand.whole();
    known.retain(|one| one.record.key.variable != "10fg");
    let quiet = known.clone();
    let refused = |known: &[Available], expected: Absence| {
        let inputs = stand.read(known);
        for row in inputs
            .rows
            .iter()
            .filter(|row| row.quantity == OutingQuantity::Gust)
        {
            assert!(row.found.is_err());
        }
        let found = reason(&inputs, 5, OutingQuantity::Gust, largest(33, 36));
        assert_eq!(found, Some(expected));
        let outing = outing(&inputs, 1, 12);
        assert!(outing.gust.is_err() && outing.temperature.is_ok() && outing.water.is_ok());
    };
    refused(&quiet, Absence::Missing);
    let members = || (1..MEMBERS).map(|member| Some(u16::from(member)));
    let with = |timings: &dyn Fn(i64) -> Vec<Timing>| {
        let mut known = quiet.clone();
        for member in members().chain([None]) {
            for lead_h in (3..=LAST_LEAD_H).step_by(3) {
                let fields = timings(lead_h).into_iter();
                known.extend(fields.map(|timing| stand.field(member, "10fg", timing)));
            }
        }
        known
    };
    refused(&with(&|end| vec![at(end)]), Absence::OtherTiming(at(36)));
    // The files up to +90 h have only the last hour of every three.
    let last_hour = with(&|end| vec![largest(end - 1, end)]);
    refused(&last_hour, Absence::OtherTiming(largest(35, 36)));
    // The wind stays unknown, the cold and the water are still counted.
    let chances = Chances::of(&outing(&stand.read(&last_hour), 1, 12), LIMITS);
    let known = [chances.cold, chances.wet, chances.cold_and_wet];
    assert_eq!(
        known.map(|one| one.map(Votes::count)),
        [Some(14), Some(51), Some(14)]
    );
    assert_eq!([chances.wind, chances.wind_or_cold, chances.any], [None; 3]);
    // One value repeated for every hour.
    let repeated = with(&|end| {
        (end - 3..end)
            .map(|start| largest(start, start + 1))
            .collect()
    });
    refused(&repeated, Absence::OtherTiming(largest(35, 36)));
}

#[test]
fn one_physical_value_has_one_key() {
    let stand = Stand::new("keys");
    let ours = stand.field(Some(3), "10fg", largest(33, 36)).record.key;
    let of_noaa = FieldKey {
        source: "gefs025".parse().unwrap(),
        ..ours.clone()
    };
    let key = |field: &FieldKey, node| PhysicalKey {
        field: field.clone(),
        node,
    };
    let keys = HashSet::from([key(&ours, 1), key(&ours, 2), key(&of_noaa, 1)]);
    assert_eq!(keys.len(), 3);

    // The other model does not take part, even where ours has nothing.
    let mut known = stand.whole();
    find(&mut known, Some(3), "10fg", largest(33, 36))
        .record
        .key = of_noaa;
    let inputs = stand.read(&known);
    let found = reason(&inputs, 3, OutingQuantity::Gust, largest(33, 36));
    assert_eq!(found, Some(Absence::Missing));
    let node = |node| {
        let place = (&stand.geometry, node);
        let inputs =
            OutingInputs::read(&known, (cutoff(), BISHKEK), hour(0), place, &stand.store).unwrap();
        let row = row(&inputs, 1, OutingQuantity::Temperature, at(36));
        (row.key.clone(), row.found.as_ref().unwrap().original)
    };
    let ((first, one), (second, two)) = (node(1), node(2));
    assert_eq!(first.field, second.field);
    assert_ne!(first, second);
    assert_eq!(
        (one.to_bits(), two.to_bits()),
        (0.5_f32.to_bits(), 251.0_f32.to_bits())
    );
}

#[test]
fn later_revision_does_not_change_the_old_cutoff() {
    let stand = Stand::new("revisions");
    let mut catalog = Catalog::open(&stand.dir, Mode::Shadow).unwrap();
    catalog.put_geometry(&stand.geometry).unwrap();
    let mut admit = |record: &FieldRecord, time: &str| {
        let time: UtcInstant = time.parse().unwrap();
        let mut record = record.clone();
        (record.first_seen, record.received_at, record.decoded_at) = (time, time, time);
        catalog
            .admit(Origin::Live, &[record], || Some(time))
            .unwrap();
        catalog.close(UtcHour::floor(time.second())).unwrap();
    };
    let first = stand.field(Some(4), "2t", at(36)).record;
    admit(&first, "2026-11-16T12:00:00Z");
    let known = |cutoff: UtcHour| {
        let catalog = Catalog::open(&stand.dir, Mode::Shadow).unwrap();
        let source = IFS_ENSEMBLE.parse().unwrap();
        catalog
            .known_at(cutoff, &source, (hour(0), hour(0)))
            .unwrap()
    };
    let before = known(cutoff());
    let old = stand.read(&before);
    assert_eq!(reason(&old, 4, OutingQuantity::Temperature, at(36)), None);

    let mut second = first.clone();
    (second.sha256, second.bytes) = stand.keep(Some(200.0));
    admit(&second, "2026-11-16T12:00:00.000000001Z");
    let withdrawn = FieldRecord {
        rejection: Some("withdrawn".to_owned()),
        ..second
    };
    admit(&withdrawn, "2026-11-16T13:30:00Z");
    let after = known(cutoff());
    assert_eq!(stand.read(&after), old);

    catalog.close(hour(14).try_into().unwrap()).unwrap();
    let place = (&stand.geometry, NODE);
    let read = |known, lead_h| {
        let cutoff = hour(lead_h).try_into().unwrap();
        OutingInputs::read(known, (cutoff, BISHKEK), hour(0), place, &stand.store)
    };
    let corrected = known(hour(13).try_into().unwrap());
    let inputs = read(&corrected, 13).unwrap();
    let found = row(&inputs, 4, OutingQuantity::Temperature, at(36));
    let found = found.found.as_ref().unwrap();
    assert_eq!(
        (found.revision, found.original.to_bits()),
        (2, 200.0_f32.to_bits())
    );
    // The good revisions before it do not come back.
    let last = known(hour(14).try_into().unwrap());
    let inputs = read(&last, 14).unwrap();
    let found = reason(&inputs, 4, OutingQuantity::Temperature, at(36));
    assert_eq!(found, Some(Absence::Rejected("withdrawn".to_owned())));
    assert!(matches!(read(&last, 12), Err(OutingError::AfterCutoff)));
}

#[test]
fn lost_values_are_not_zeros() {
    let stand = Stand::new("lost");
    let mut known = stand.whole();
    let absent = Sha256Digest::of(b"evicted");
    find(&mut known, Some(1), "2t", at(42)).record.sha256 = absent;
    find(&mut known, Some(2), "tp", total(48)).record.sha256 = stand.keep(None).0;
    find(&mut known, Some(3), "10fg", largest(60, 63))
        .record
        .unit = SourceUnit::Percent;
    let other = Excerpt::new(0.0, vec![Some(1.0); 3]).unwrap();
    let other = stand.store.put_object(&other.encode().unwrap()).unwrap();
    find(&mut known, Some(4), "2t", at(84)).record.sha256 = other;
    // The sum has started anew, or falls by more than packing explains.
    let bound = find(&mut known, Some(5), "tp", total(75));
    bound.record.key.timing = Timing::Over(hours(72, 75), Statistic::Sum);
    find(&mut known, Some(6), "tp", total(84)).record.sha256 = stand.keep(Some(0.0)).0;

    let inputs = stand.read(&known);
    let reason = |member, quantity, timing| reason(&inputs, member, quantity, timing).unwrap();
    let lost = reason(1, OutingQuantity::Temperature, at(42));
    assert!(matches!(lost, Absence::Unreadable(_)));
    assert_eq!(
        reason(2, OutingQuantity::Water, total(48)),
        Absence::NoValue
    );
    let unit = reason(3, OutingQuantity::Gust, largest(60, 63));
    assert_eq!(unit, Absence::Incompatible(Difference::Unit));
    let nodes = reason(4, OutingQuantity::Temperature, at(84));
    assert_eq!(nodes, Absence::Unreadable("other nodes".to_owned()));
    let start = Timing::Over(hours(72, 75), Statistic::Sum);
    let restarted = reason(5, OutingQuantity::Water, total(75));
    assert_eq!(restarted, Absence::OtherTiming(start));
    let fallen = inputs.water(6, hours(81, 84));
    assert!(matches!(fallen, Err(NoPart::Negative(_))));

    // Each loss takes away only what depends on it.
    assert!(outing(&inputs, 1, 12).has_all());
    let longer = outing(&inputs, 1, 18);
    assert_eq!(longer.temperature, Err(vec![Loss::Absent(1, hour(42))]));
    assert!(longer.gust.is_ok() && longer.water.is_ok());
    let second = outing(&inputs, 2, 12);
    assert!(second.has_wind_and_cold());
    assert_eq!(second.water, Err(vec![Loss::Absent(2, hours(48, 51))]));
    assert!(outing(&inputs, 2, 18).gust.is_err());
    let third = outing(&inputs, 3, 12);
    assert!(third.temperature.is_err() && third.gust.is_ok());
    assert_eq!(
        third.water,
        Err(vec![
            Loss::Absent(5, hours(72, 75)),
            Loss::Absent(5, hours(75, 78)),
            Loss::Absent(6, hours(81, 84)),
        ])
    );
}

/// J03: the numbers that the specification asks for, counted in what lies in the database
/// by the hours alone.
fn count_of_normalised(text: &str, days: &[i64], blocks: std::ops::Range<i64>) -> usize {
    let contents: serde_json::Value = serde_json::from_str(text).unwrap();
    let time = |lead_h: i64| hour(lead_h).to_string();
    let mut count = 0;
    for member in contents["members"].as_array().unwrap() {
        let has = |quantity: &str, timing: serde_json::Value| {
            let rows = member["rows"].as_array().unwrap().iter();
            let ours = rows.filter(|row| row["quantity"] == quantity && row["timing"] == timing);
            ours.filter(|row| row["found"]["Ok"]["value"].is_f64())
                .count()
        };
        let sum = |lead_h| {
            let over = serde_json::json!({"over": [[time(0), time(lead_h)], "sum"]});
            has("water", over)
        };
        for day in days {
            let start = 24 * day;
            // The first moment of the main hours has no block before it.
            if blocks.start == 0 {
                count += has("temperature", serde_json::json!({"instant": time(start)}));
            }
            for block in blocks.clone() {
                let (from, to) = (start + 3 * block, start + 3 * block + 3);
                let over = serde_json::json!({"over": [[time(from), time(to)], "max"]});
                count += has("temperature", serde_json::json!({"instant": time(to)}));
                count += has("gust", over) + sum(from) * sum(to);
            }
        }
    }
    count
}

#[test]
fn kept_values_outlive_the_fields() {
    let stand = Stand::new("kept");
    let snapshot = Sha256Digest::of(b"snapshot");
    let mut records = stand.whole();
    // A gap is kept too.
    find(&mut records, Some(8), "2t", at(63)).record.rejection = Some("withdrawn".to_owned());
    let mut catalog = Catalog::open(&stand.dir, Mode::Shadow).unwrap();
    catalog.put_geometry(&stand.geometry).unwrap();
    let records: Vec<_> = records.into_iter().map(|one| one.record).collect();
    let ready: UtcInstant = "2026-11-16T09:00:00.000000007Z".parse().unwrap();
    catalog
        .admit(Origin::Live, &records, || Some(ready))
        .unwrap();
    catalog.close(cutoff()).unwrap();
    let mut known = Vec::new();
    for source in [CONTROL, IFS_ENSEMBLE] {
        let runs = (hour(0), hour(0));
        let source = source.parse().unwrap();
        known.extend(catalog.known_at(cutoff(), &source, runs).unwrap());
    }
    let inputs = stand.read(&known);
    let mut log = ForecastLog::open(&stand.dir).unwrap();
    let place = (stand.geometry.id(), NODE);
    assert_eq!(OutingInputs::kept(&log, cutoff(), place).unwrap(), None);
    let frozen_at: UtcInstant = "2026-11-16T12:03:00Z".parse().unwrap();
    let kept = inputs.keep(&mut log, snapshot, || Some(frozen_at));
    assert_eq!(kept.unwrap(), Admission::New(1));

    // A forecast says which set it is made of.
    let id = |log: &ForecastLog| {
        let kept = OutingInputs::kept(log, cutoff(), place).unwrap();
        kept.unwrap().id.to_string()
    };
    let forecast = ForecastKey {
        cutoff: cutoff(),
        site: "0p25-2".to_owned(),
        site_version: stand.geometry.id(),
        variant: "window-w1".to_owned(),
    };
    let name = id(&log);
    log.freeze(&forecast, snapshot, (&name, &[]), || Some(frozen_at))
        .unwrap();

    drop((catalog, log));
    for lost in ["objects", "catalog"] {
        fs::remove_dir_all(stand.dir.join(lost)).unwrap();
    }
    let store = SnapshotStore::open(&stand.dir, Mode::Shadow).unwrap();
    let place_there = (&stand.geometry, NODE);
    let empty =
        OutingInputs::read(&known, (cutoff(), BISHKEK), hour(0), place_there, &store).unwrap();
    assert!(empty.rows.iter().all(|row| row.found.is_err()));

    let mut log = ForecastLog::open(&stand.dir).unwrap();
    let kept = OutingInputs::kept(&log, cutoff(), place).unwrap().unwrap();
    assert_eq!((kept.snapshot, kept.frozen_at), (snapshot, frozen_at));
    let forecast = log.read(&forecast).unwrap().unwrap();
    assert_eq!(
        (forecast.details, forecast.snapshot),
        (kept.id.to_string(), kept.snapshot)
    );
    assert_eq!(kept.inputs, inputs);
    for (days, hours) in [(1, 12), (2, 12), (3, 12), (1, 18), (2, 18)] {
        let again = outing(&kept.inputs, days, hours);
        assert_eq!(again, outing(&inputs, days, hours));
        assert_eq!(again.has_all(), (days, hours) != (2, 18));
    }
    let first = row(&kept.inputs, 1, OutingQuantity::Temperature, at(36));
    let first = first.found.as_ref().unwrap();
    assert_eq!(first.ready_at, ready);
    assert_eq!(first.original.to_bits(), 251.0_f32.to_bits());
    assert_eq!(kept.inputs.surface.surface_m, Some(3205.0));

    // The first set stays.
    let again = inputs.keep(&mut log, snapshot, || None);
    assert_eq!(again.unwrap(), Admission::Repeated(1));
    let other = empty.keep(&mut log, snapshot, || None);
    assert_eq!(other.unwrap(), Admission::Conflict);
    assert_eq!(id(&log), name);
}

#[test]
fn whole_set_has_all_the_numbers_of_the_specification() {
    let stand = Stand::new("numbers");
    let known = stand.whole();
    let mut log = ForecastLog::open(&stand.dir).unwrap();
    let inputs = stand.read(&known);
    let snapshot = Sha256Digest::of(b"snapshot");
    let now = || Some("2026-11-16T12:03:00Z".parse().unwrap());
    inputs.keep(&mut log, snapshot, now).unwrap();
    let key = ForecastKey {
        cutoff: cutoff(),
        site: "0p25-2".to_owned(),
        site_version: stand.geometry.id(),
        variant: "window-w1-inputs".to_owned(),
    };
    let text = log.read(&key).unwrap().unwrap().details;
    assert_eq!(count_of_normalised(&text, &[1, 2, 3], 0..4), 1989);
    assert_eq!(count_of_normalised(&text, &[1, 2], 4..6), 612);
    // The third day has no reserve, although the run is longer.
    assert_eq!(count_of_normalised(&text, &[3], 4..6), 0);
    assert!(text.len() < 1_000_000, "{} bytes", text.len());
    assert!(inputs.losses().is_empty());

    let kept = OutingInputs::kept(&log, cutoff(), (stand.geometry.id(), NODE));
    assert_eq!(kept.unwrap().unwrap().id, Sha256Digest::of(text.as_bytes()));
    // The same text under the name of the other node.
    let wrong = ForecastKey {
        site: "0p25-1".to_owned(),
        ..key
    };
    log.freeze(&wrong, snapshot, (&text, &[]), now).unwrap();
    let kept = OutingInputs::kept(&log, cutoff(), (stand.geometry.id(), 1));
    assert!(matches!(kept, Err(OutingError::Kept(_))));
}

#[test]
fn losses_tell_the_member_the_time_and_the_quantity() {
    let stand = Stand::new("losses");
    let whole = stand.whole();
    let read = |known: &[Available]| {
        let inputs = stand.read(known);
        let losses = inputs.losses().into_iter().map(|one| {
            let support = one.support;
            let use_of = (support.days, support.is_reserve, support.role);
            (
                one.member,
                support.quantity,
                use_of,
                support.target,
                one.reason,
            )
        });
        (losses.collect::<Vec<_>>(), inputs)
    };
    let amount = |start_h, end_h| Timing::Over(hours(start_h, end_h), Statistic::Sum);

    // +42 h takes the cold away from the longer first day alone.
    let mut known = whole.clone();
    known.retain(|one| {
        let key = &one.record.key;
        (key.member, key.variable.as_str(), key.timing) != (Some(7), "2t", at(42))
    });
    let (losses, inputs) = read(&known);
    let temperature = OutingQuantity::Temperature;
    assert_eq!(
        losses,
        [(
            7,
            temperature,
            (1, true, Role::Instant),
            at(42),
            Absence::Missing
        )]
    );
    let longer = outing(&inputs, 1, 18);
    assert!(longer.temperature.is_err() && longer.gust.is_ok() && longer.water.is_ok());
    assert!(outing(&inputs, 1, 12).has_all() && outing(&inputs, 2, 18).has_all());

    // Without its start the first amount is not made of a sum of another run.
    let mut known = whole.clone();
    find(&mut known, Some(3), "tp", total(24)).record.key.run = hour(-24);
    let (losses, inputs) = read(&known);
    let run = Absence::Incompatible(Difference::Run);
    let water = OutingQuantity::Water;
    assert_eq!(
        losses,
        [(3, water, (1, false, Role::AccStart), amount(24, 27), run)]
    );
    assert_eq!(inputs.water(3, hours(24, 27)), Err(NoPart::Absent));
    assert!(inputs.water(3, hours(27, 30)).is_ok());
    let first = outing(&inputs, 1, 12);
    assert!(first.water.is_err() && first.has_wind_and_cold());

    // Both sums are there, but the later one is less. A shared bound is lost twice.
    let mut known = whole;
    find(&mut known, Some(6), "tp", total(84)).record.sha256 = stand.keep(Some(0.0)).0;
    find(&mut known, Some(9), "tp", total(54)).record.sha256 = stand.keep(None).0;
    let (losses, _) = read(&known);
    assert_eq!(
        losses,
        [
            (
                9,
                water,
                (2, false, Role::AccEnd),
                amount(51, 54),
                Absence::NoValue
            ),
            (
                9,
                water,
                (2, false, Role::AccStart),
                amount(54, 57),
                Absence::NoValue
            ),
            (
                6,
                water,
                (3, false, Role::AccEnd),
                amount(81, 84),
                Absence::Decreased
            ),
        ]
    );
}

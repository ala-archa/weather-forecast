//! Values of the ensemble for the outings: J02 of the addendum about whole outings.

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use ala::core::{Loss, MEMBERS, NoPart, Outing, Window};
use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Interval, Level, Mode, Origin,
    PhysicalKey, Sha256Digest, SourceUnit, Statistic, SurfaceNode, Timing, UtcHour, UtcInstant,
    UtcSecond,
};
use ala::ingest::{
    Absence, Excerpt, IFS_ENSEMBLE, IFS_GRID, OutingError, OutingInputs, OutingQuantity, Role, Row,
};
use ala::store::{Available, Catalog, SnapshotStore};

mod common;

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

    fn try_read<'a>(&self, known: &'a [Available]) -> Result<OutingInputs<'a>, OutingError> {
        let place = (&self.geometry, NODE);
        OutingInputs::read(known, cutoff(), hour(0), place, &self.store)
    }

    fn read<'a>(&self, known: &'a [Available]) -> OutingInputs<'a> {
        self.try_read(known).unwrap()
    }
}

fn outing(inputs: &OutingInputs<'_>, days: u32, hours: u32) -> Outing {
    let window = Window::after(cutoff(), days, 6, hours).unwrap();
    Outing::new(window, &inputs.id, &inputs.samples())
}

fn row<'a, 'b>(
    inputs: &'b OutingInputs<'a>,
    member: u8,
    quantity: OutingQuantity,
    timing: Timing,
) -> &'b Row<'a> {
    let is_it = |row: &&Row<'_>| {
        (row.member, row.quantity, row.key.field.timing) == (member, quantity, timing)
    };
    let mut found = inputs.rows.iter().filter(is_it);
    let row = found.next().unwrap();
    assert!(found.next().is_none());
    row
}

fn reason(
    inputs: &OutingInputs<'_>,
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

    // The source keeps its own value and unit next to ours.
    let coldest = row(&inputs, 1, OutingQuantity::Temperature, at(36));
    let coldest = coldest.found.as_ref().unwrap();
    assert_eq!(coldest.original.to_bits(), 251.0_f32.to_bits());
    assert_eq!(coldest.field.record.unit, SourceUnit::Kelvin);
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
    let source = |inputs: &OutingInputs<'_>| -> BTreeSet<(String, Option<u16>)> {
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
    refused(&known, &[(7, Absence::Incompatible("grid"))]);
    let mut known = whole.clone();
    let one = find(&mut known, Some(7), "2t", at(84));
    one.record.geometry = geometry(3249.0).id();
    refused(&known, &[(7, Absence::Incompatible("surface"))]);
    let mut known = whole.clone();
    find(&mut known, Some(7), "2t", at(84)).record.key.run = hour(12);
    refused(&known, &[(7, Absence::Incompatible("run"))]);
    let mut known = whole.clone();
    find(&mut known, None, "2t", at(84)).record.key.access = Access::SingleRunApi;
    refused(&known, &[(0, Absence::Incompatible("access"))]);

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
    let error = OutingInputs::read(&whole, cutoff(), hour(0), place, &stand.store);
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
        let inputs = OutingInputs::read(&known, cutoff(), hour(0), place, &stand.store).unwrap();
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
        OutingInputs::read(known, cutoff, hour(0), place, &stand.store)
    };
    let corrected = known(hour(13).try_into().unwrap());
    let inputs = read(&corrected, 13).unwrap();
    let found = row(&inputs, 4, OutingQuantity::Temperature, at(36));
    let found = found.found.as_ref().unwrap();
    assert_eq!(
        (found.field.revision, found.original.to_bits()),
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
    assert_eq!(unit, Absence::Incompatible("unit"));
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

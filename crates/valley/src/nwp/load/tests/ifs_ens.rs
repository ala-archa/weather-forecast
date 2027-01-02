//! The ensemble of IFS: one file has all members, but not always the control.

use ala::domain::{UtcHour, UtcOffset};
use ala::ingest::{Absence, OutingInputs, OutingQuantity};

use super::super::super::product::{IFS_ENS025, IFS025};
use super::ifs::{near, publish_of};
use super::*;

const START: [&str; 3] = ["2t", "10u", "10v"];
const LATER: [&str; 5] = ["2t", "10u", "10v", "10fg", "tp"];

/// Fields of these members at a lead. Every member has its own temperature.
pub(crate) fn messages(members: impl Iterator<Item = u8>, lead_h: u32) -> Vec<Message> {
    let names = if lead_h == 0 { &START[..] } else { &LATER[..] };
    let mut all = Vec::new();
    for member in members {
        for name in names {
            let mut one = near(name, lead_h);
            one.member = Some(member);
            if *name == "2t" {
                one.value = 220.0 + f32::from(member);
            }
            all.push(one);
        }
    }
    // The numbers are not in order in the real files.
    all.reverse();
    all
}

/// The deterministic run is already in the catalog up to a lead.
fn stand(name: &str, last_lead_h: u32) -> Stand {
    let mut stand = Stand::empty(name, &IFS025);
    for lead_h in (0..=last_lead_h).step_by(3) {
        let all = super::ifs::messages(lead_h);
        publish_of(&IFS025, &stand, 0, lead_h, &all);
    }
    let report = stand.load(last_lead_h);
    assert!(report.is_complete(), "{report:?}");
    stand.site().asked.clear();
    stand.product = &IFS_ENS025;
    stand
}

fn members(stand: &Stand, name: &str, timing: Timing) -> Vec<u16> {
    let mut found: Vec<u16> = stand
        .fields(RUN)
        .iter()
        .map(|one| &one.record.key)
        .filter(|key| key.variable == name && key.timing == timing)
        .map(|key| key.member.unwrap())
        .collect();
    found.sort_unstable();
    found
}

#[test]
fn deterministic_run_is_the_control_of_new_files() {
    let stand = stand("ens-new", 3);
    for lead_h in [0, 3] {
        let all = messages(1..=50, lead_h);
        publish_of(&IFS_ENS025, &stand, 0, lead_h, &all);
    }
    let report = stand.load(3);
    assert!(report.is_complete(), "{report:?}");
    // The control is one more, but it is not loaded again.
    let (perturbed, control) = (50 * (START.len() + LATER.len()), START.len() + LATER.len());
    assert_eq!((report.new, report.known), (perturbed, control));
    let fields = stand.fields(RUN);
    assert_eq!(fields.len(), perturbed);
    let expected: Vec<u16> = (1..=50).collect();
    // The interval of the gust and the start of the sum stay as they are.
    for (name, timing) in [
        ("2t", at(0)),
        ("2t", at(3)),
        ("10fg", over(2, 3, Statistic::Max)),
        ("tp", over(0, 3, Statistic::Sum)),
    ] {
        assert_eq!(members(&stand, name, timing), expected, "{name}");
    }
    for one in &fields {
        let key = &one.record.key;
        if key.variable == "2t" {
            let value = 220.0 + f32::from(key.member.unwrap());
            assert_eq!(stand.excerpt(&one.record).values()[0], Some(value));
        }
    }
    // Both have the same nodes and the same surface.
    let source = IFS025.source.parse().unwrap();
    let run = RUN.parse().unwrap();
    let deterministic = stand.catalog().loaded(&source, run).unwrap();
    assert_eq!(fields[0].record.geometry, deterministic[0].record.geometry);

    stand.site().asked.clear();
    let again = stand.load(3);
    assert!(again.is_complete());
    assert_eq!(again.known, perturbed + control);
    assert!(stand.site().asked.is_empty());
}

#[test]
fn control_of_old_files_is_taken_once() {
    let stand = stand("ens-old", 0);
    let mut all = messages(0..=50, 0);
    publish_of(&IFS_ENS025, &stand, 0, 0, &all);
    let report = stand.load(0);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!((report.new, report.known), (51 * START.len(), 0));
    let expected: Vec<u16> = (0..=50).collect();
    assert_eq!(members(&stand, "2t", at(0)), expected);

    // Where the old control lacks something the deterministic run does not replace it.
    let stand = self::stand("ens-lack", 0);
    all.retain(|one| (one.name, one.member) != ("10v", Some(0)));
    publish_of(&IFS_ENS025, &stand, 0, 0, &all);
    for _ in 0..2 {
        let report = stand.load(0);
        let failures = report.failures.iter().map(|one| one.field.as_str());
        assert!(failures.eq(["10v of member 0"]), "{report:?}");
    }
    assert_eq!(members(&stand, "10v", at(0)), expected[1..]);
}

#[test]
fn doubtful_members_are_left_out() {
    let stand = stand("ens-doubt", 0);
    let mut all = messages(0..=50, 0);
    let place = |all: &[Message], name: &str, member: u8| {
        let mut all = all.iter();
        all.position(|one| (one.name, one.member) == (name, Some(member)))
            .unwrap()
    };
    // Two controls and two members of one number, although their lengths are the same.
    for (name, member) in [("2t", 0), ("10u", 9)] {
        let twice = all[place(&all, name, member)].clone();
        all.push(twice);
    }
    all.remove(place(&all, "10v", 23));
    publish_of(&IFS_ENS025, &stand, 0, 0, &all);
    let report = stand.load(0);
    assert!(!report.is_complete() && report.stopped.is_none());
    let mut failures: Vec<(&str, &str)> = report
        .failures
        .iter()
        .map(|one| {
            let reason = one.reason.split(" EcmwfKey").next().unwrap();
            (one.field.as_str(), reason)
        })
        .collect();
    failures.sort_unstable();
    assert_eq!(
        failures,
        [
            ("10u of member 9", "different fields"),
            ("10v of member 23", "no field"),
            ("2t of member 0", "different fields"),
        ]
    );
    assert_eq!(members(&stand, "2t", at(0)), (1..=50).collect::<Vec<_>>());
    assert_eq!(report.new, 51 * START.len() - 3);
}

#[test]
fn ensemble_needs_the_deterministic_run() {
    let mut stand = Stand::empty("ens-alone", &IFS_ENS025);
    for lead_h in [0, 3] {
        // Two members are enough to see the difference.
        publish_of(&IFS_ENS025, &stand, 0, lead_h, &messages(1..=2, lead_h));
    }
    assert!(matches!(
        stand.try_load(RUN, 3),
        Err(LoadError::NoSurface(_))
    ));
    assert!(stand.site().asked.is_empty());

    // It has come only up to +0 h, so there is no control later.
    publish_of(&IFS025, &stand, 0, 0, &super::ifs::messages(0));
    stand.product = &IFS025;
    stand.load(0);
    stand.product = &IFS_ENS025;
    let report = stand.load(3);
    assert_eq!(report.known, START.len());
    let failures = report.failures.iter();
    let controls = failures.filter(|one| one.field.ends_with(" of member 0"));
    let mut names = Vec::new();
    for one in controls {
        assert_eq!(one.lead_h, 3);
        assert!(one.reason.contains("deterministic"), "{}", one.reason);
        names.push(one.field.split(' ').next().unwrap());
    }
    assert_eq!(names, LATER);
    let wrong = stand.try_load("2026-12-29T18:00:00Z", 0);
    assert!(matches!(wrong, Err(LoadError::Run(12))));
}

#[test]
fn list_of_fields_is_that_of_the_specification() {
    let ours = specified(&IFS_ENS025, None);
    assert_eq!(ours["surface"], names(&IFS_ENS025.variables));
    assert_eq!(ours["members"]["first"], 1);
    let last = ours["members"]["last"].as_u64().unwrap();
    let members = IFS_ENS025.members.of_file(None);
    assert!(
        members
            .iter()
            .flatten()
            .copied()
            .map(u64::from)
            .eq(0..=last)
    );
    let control = IFS_ENS025.control.unwrap().source;
    assert_eq!(ours["members"]["control_source"], control);

    // The real message of the member 42.
    let run: UtcSecond = RUN.parse().unwrap();
    let name = format!("{FIXTURES}fixtures/ifs_ens42_f072");
    let index = fs::read(format!("{name}.index")).unwrap();
    let index = Listing::Ecmwf(Index::ecmwf(&index, None).unwrap());
    let bytes = fs::read(format!("{name}.grib2")).unwrap();
    let mut aloft = IFS025.variables.iter().filter(|one| one.name == "t");
    let variable = aloft.nth(1).unwrap();
    let periods = variable.wanted(72).concat();
    let read = |member| {
        cut(
            &bytes,
            area(),
            (&IFS_ENS025, variable, member),
            run,
            &periods,
        )
    };
    for (member, is_right) in [(Some(42), true), (Some(41), false), (Some(0), false)] {
        let wish = wish_of(variable, member, periods.clone());
        let found = find(&IFS_ENS025, &index, &wish, run);
        assert_eq!(found.is_ok(), is_right, "{member:?}");
        assert_eq!(read(member).is_ok(), is_right, "{member:?}");
    }
    assert!(read(None).is_err());
}

/// J02: what the loader keeps is what the outings look for.
#[test]
fn outings_find_the_native_values_of_a_loaded_run() {
    let last_lead_h = 36;
    let stand = stand("ens-outing", last_lead_h);
    for lead_h in (0..=last_lead_h).step_by(3) {
        let mut all = messages(1..=2, lead_h);
        for one in all.iter_mut().filter(|one| one.name == "tp") {
            one.value = lead_h as f32 / 1000.0;
        }
        publish_of(&IFS_ENS025, &stand, 0, lead_h, &all);
    }
    assert!(stand.load(last_lead_h).stopped.is_none());

    let cutoff: UtcHour = "2026-12-29T14:00:00Z".parse().unwrap();
    let catalog = stand.catalog();
    catalog.close(cutoff).unwrap();
    let mut known = Vec::new();
    for product in [&*IFS025, &*IFS_ENS025] {
        let source = product.source.parse().unwrap();
        let runs = (hour(0), hour(0));
        known.extend(catalog.known_at(cutoff, &source, runs).unwrap());
    }
    let geometry = catalog.geometry(known[0].record.geometry).unwrap();
    let node = geometry.nearest(42.534_94, 74.528_937).unwrap();
    assert_eq!((node.lat, node.lon), (42.5, 74.5));
    let store = SnapshotStore::open(&stand.dir, Mode::Shadow).unwrap();
    let place = (&geometry, node.index);
    let local = UtcOffset::from_minutes(360);
    let inputs = OutingInputs::read(&known, (cutoff, local), hour(0), place, &store).unwrap();

    let ours = inputs.supports.iter();
    let main: Vec<_> = ours
        .filter(|one| one.days == 1 && !one.is_reserve)
        .collect();
    assert_eq!(main.len(), 5 + 4 + 2 * 4);
    for support in main {
        for row in inputs.rows_of(support) {
            let found = row.found.as_ref();
            match (row.member, support.quantity, support.timing) {
                // Only the last hour of every three is known so early.
                (0..=2, OutingQuantity::Gust, Timing::Over(block, _)) => {
                    let last = Interval::ending_at(block.end(), 3600).unwrap();
                    let last = Timing::Over(last, Statistic::Max);
                    assert_eq!(found, Err(&Absence::OtherTiming(last)));
                }
                (0..=2, quantity, _) => {
                    let found = found.unwrap();
                    let expected = match (quantity, row.member) {
                        (OutingQuantity::Temperature, 0) => 265.25,
                        (OutingQuantity::Temperature, member) => 220.0 + f32::from(member),
                        _ => continue,
                    };
                    assert_eq!(found.original, expected);
                }
                _ => assert_eq!(found, Err(&Absence::Missing)),
            }
        }
    }
    let block = Interval::new(hour(33), hour(36)).unwrap();
    assert!((inputs.water(2, block).unwrap().amount - 3.0).abs() < 1e-4);
}

//! The learned model: fewer fields, other units, and what is absent stays absent.

use ala::domain::Family;
use ala::ingest::AIFS_COLUMN;

use super::super::super::product::{AIFS025, IFS025};
use super::ifs::{PROFILE, aloft, near, publish_of};
use super::*;

/// Fields of the lead 0 and of all the others.
const START: usize = 6 + PROFILE;
const LATER: usize = 9 + PROFILE;

/// Everything that a file has at a lead. Sums are there at +0 h too, as zeros.
fn messages(lead_h: u32) -> Vec<Message> {
    let mut all: Vec<Message> = ["2t", "2d", "sp", "10u", "10v", "tp", "tcc", "ssrd", "sf"]
        .map(|name| near(name, lead_h))
        .to_vec();
    for one in &mut all {
        (one.parameter, one.value) = match one.name {
            "tp" => ([0, 1, 52], 4.5),
            "sf" => ([0, 1, 53], 3.5),
            "tcc" => ([0, 6, 1], 75.0),
            _ => (one.parameter, one.value),
        };
        if lead_h == 0 && one.period.2.is_some() {
            one.value = 0.0;
        }
    }
    for level in [850, 700, 600, 500, 400, 300] {
        for name in ["z", "gh", "t", "q", "u", "v"] {
            all.push(aloft(name, level, lead_h));
        }
    }
    if lead_h == 0 {
        all.push(near("z", 0));
    }
    all
}

fn stand(name: &str, leads: &[u32]) -> Stand {
    let stand = Stand::empty(name, &AIFS025);
    for lead_h in leads {
        publish_of(&AIFS025, &stand, 0, *lead_h, &messages(*lead_h));
    }
    stand
}

#[test]
fn run_is_a_source_of_its_own_without_a_voice() {
    let stand = stand("aifs-run", &[0, 6, 12]);
    let report = stand.load(12);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.new, START + 2 * LATER);
    let fields = stand.fields(RUN);
    assert_eq!(fields.len(), report.new + 1);
    // Only every sixth hour is asked for.
    assert_eq!(stand.site().asked.len(), 3 + fields.len() + 1);

    let source = fields[0].record.key.source.clone();
    assert_eq!(source.to_string(), "aifs025");
    assert_eq!(Family::of(&source), None);
    let run = RUN.parse().unwrap();
    let ifs = IFS025.source.parse().unwrap();
    assert!(stand.catalog().loaded(&ifs, run).unwrap().is_empty());

    let total = over(0, 12, Statistic::Sum);
    for (name, timing, unit, value) in [
        ("2t", at(12), "K", 265.25),
        ("tp", total, "kg m**-2", 4.5),
        ("sf", total, "kg m**-2", 3.5),
        ("ssrd", total, "J m**-2", 3.6e6),
        ("tcc", at(12), "%", 75.0),
    ] {
        let record = stand.field(name, timing);
        assert_eq!(record.unit.to_string(), unit, "{name}");
        assert_eq!(stand.excerpt(&record).values(), &[Some(value); NODES]);
    }
    let geometry = stand.catalog().geometry(fields[0].record.geometry).unwrap();
    let store = SnapshotStore::open(&stand.dir, Mode::Shadow).unwrap();
    let place = (&geometry, geometry.nodes()[0].index);
    let times = (hour(0), hour(12));
    let profile = read_profile(&AIFS_COLUMN, &fields, times, place, &store).unwrap();
    let heights: Vec<f64> = profile.levels().iter().map(|one| one.height).collect();
    assert_eq!(heights, [4500.0, 5800.0, 7100.0]);
}

#[test]
fn absent_fields_do_not_become_zeros() {
    let stand = stand("aifs-absent", &[0]);
    let mut some = messages(6);
    some.retain(|one| one.name != "sf" && (one.name, one.place.as_str()) != ("q", "600"));
    publish_of(&AIFS025, &stand, 0, 6, &some);
    let report = stand.load(6);
    assert!(!report.is_complete() && report.stopped.is_none());
    let absent = report.failures.iter().map(|one| one.field.as_str());
    assert!(absent.eq(["sf", "q at 600 hPa"]), "{report:?}");
    assert_eq!(report.new, START + LATER - 2);
    let fields = stand.fields(RUN);
    let mut found: BTreeSet<&str> = fields
        .iter()
        .map(|one| one.record.key.variable.as_str())
        .collect();
    // Neither a gust nor CAPE is made up, nor the snow that has not come.
    let expected = "2t 2d sp 10u 10v tp tcc ssrd z gh t q u v".split(' ');
    for name in expected {
        assert!(found.remove(name), "{name}");
    }
    assert!(found.is_empty(), "{found:?}");
    // The zeros of the lead 0 are sums over nothing.
    let sums = fields.iter().map(|one| one.record.key.timing);
    let mut sums = sums.filter(|one| matches!(one, Timing::Over(..)));
    assert!(sums.all(|one| one == over(0, 6, Statistic::Sum)));
}

#[test]
fn list_of_fields_is_that_of_the_specification() {
    let ours = specified(&AIFS025, None);
    let (near, aloft) = AIFS025.variables.split_at(9);
    assert_eq!(ours["surface"], names(near));
    assert_eq!(ours["static"], serde_json::json!([AIFS025.surface.name]));
    assert_eq!(ours["pressure_leads"], ours["surface_leads"]);
    let levels = AIFS_COLUMN.levels_hpa;
    assert_eq!(ours["pressure_hpa"], serde_json::json!(levels));
    for (all, level) in aloft.chunks(5).zip(levels) {
        assert_eq!(ours["pressure"], names(all));
        let level = Level::PressureHpa(*level);
        assert!(all.iter().all(|one| one.level() == level));
    }
    assert_eq!(aloft.len(), 5 * levels.len());

    // The real files have all of it, and those of IFS are not taken for them.
    let run: UtcSecond = RUN.parse().unwrap();
    let read = |name: &str| {
        let bytes = fs::read(format!("{FIXTURES}fixtures/{name}.index")).unwrap();
        Listing::Ecmwf(Index::ecmwf(&bytes, None).unwrap())
    };
    let mut all = Vec::new();
    for lead_h in [0, 72] {
        for variable in [&AIFS025.surface].into_iter().chain(&AIFS025.variables) {
            all.extend(
                variable
                    .wanted(lead_h)
                    .into_iter()
                    .map(|periods| (lead_h, variable, periods)),
            );
        }
    }
    let files = [
        (0, read("aifs000"), read("ifs000")),
        (72, read("aifs072"), read("ifs072")),
    ];
    for (lead_h, variable, periods) in all {
        let wish = wish_of(variable, None, periods);
        let (_, own, other) = files.iter().find(|one| one.0 == lead_h).unwrap();
        find(&AIFS025, own, &wish, run).unwrap();
        assert!(find(&AIFS025, other, &wish, run).is_err());
    }
    let bytes = fs::read(format!("{FIXTURES}fixtures/aifs072.grib2")).unwrap();
    let mut aloft = AIFS025.variables.iter().filter(|one| one.name == "t");
    let variable = aloft.nth(1).unwrap();
    let periods = variable.wanted(72).concat();
    let cut = cut(&bytes, area(), (&AIFS025, variable, None), run, &periods).unwrap();
    let mut places = cut.nodes.iter();
    let node = places.position(|(_, place)| (place.lat, place.lon) == (42.5, 74.5));
    let value = f64::from(cut.excerpt.values()[node.unwrap()].unwrap());
    assert!((value - 255.251_770).abs() < 1e-4, "{value}");
}

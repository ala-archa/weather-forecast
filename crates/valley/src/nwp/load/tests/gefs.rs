//! The ensemble of NOAA: every member has its own files.

use ala::core::{Total, amount_over};
use ala::domain::Family;

use super::super::super::product::GEFS025;
use super::*;

/// Members with their control, fields of the lead 0 and of all the others.
const MEMBERS: usize = 31;
const START: usize = 3;
const LATER: usize = 4;

/// Everything that a file of a member has at a lead, with the rain of its window.
pub(crate) fn messages(member: u8, lead_h: u32, rain: f32) -> Vec<Message> {
    let near = ["GUST", "TMP", "UGRD", "VGRD", "CAPE"];
    let mut all: Vec<Message> = near.map(|name| Message::new(name, lead_h)).to_vec();
    if lead_h == 0 {
        all.push(Message::new("HGT", 0));
    } else {
        all.push(Message {
            value: rain,
            ..Message::over("APCP", (lead_h - 1) / 6 * 6, lead_h)
        });
    }
    for one in &mut all {
        one.member = Some(member);
    }
    all[1].value = 260.0 + f32::from(member);
    all
}

/// The windows start at 0 and 6 h, so the rain of +9 h is less than that of +6 h.
fn rain(member: u8, lead_h: u32) -> f32 {
    let share = match lead_h {
        3 => 0.25,
        6 => 1.0,
        _ => 0.5,
    };
    share * f32::from(member + 1)
}

pub(crate) fn publish(stand: &Stand, member: u8, lead_h: u32, messages: &[Message]) {
    let (path, _) = GEFS025.paths(RUN.parse().unwrap(), lead_h, Some(member));
    stand.site().publish_at(format!("/{path}"), 0, messages);
}

fn stand(name: &str, leads: &[u32]) -> Stand {
    let stand = Stand::empty(name, &GEFS025);
    for lead_h in leads {
        for member in 0..31 {
            let rain = rain(member, *lead_h);
            publish(&stand, member, *lead_h, &messages(member, *lead_h, rain));
        }
    }
    stand
}

/// Members that have a field.
fn members(fields: &[Available], name: &str, timing: Timing) -> Vec<u16> {
    let keys = fields.iter().map(|one| &one.record.key);
    let mut found: Vec<u16> = keys
        .filter(|key| key.variable == name && key.timing == timing)
        .map(|key| key.member.unwrap())
        .collect();
    found.sort_unstable();
    found
}

#[test]
fn members_keep_their_numbers_and_sums() {
    let stand = stand("gefs-run", &[0, 3, 6, 9]);
    let report = stand.load(9);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.new, MEMBERS * (START + 3 * LATER));
    let fields = stand.fields(RUN);
    // The surface of the control serves all of them.
    assert_eq!(fields.len(), report.new + 1);
    let geometry = stand.catalog().geometry(fields[0].record.geometry).unwrap();
    assert_eq!(geometry.nodes()[0].surface_m, Some(3205.5));

    let all: Vec<u16> = (0..31).collect();
    for (name, timing) in [
        ("TMP", at(0)),
        ("VGRD", at(9)),
        ("UGRD", at(6)),
        ("APCP", over(6, 9, Statistic::Sum)),
    ] {
        assert_eq!(members(&fields, name, timing), all, "{name}");
    }
    // The files have gusts of a moment, which nobody needs.
    assert!(fields.iter().all(|one| one.record.key.variable != "GUST"));
    let mut totals = Vec::new();
    for one in &fields {
        let (record, key) = (&one.record, &one.record.key);
        let excerpt = stand.excerpt(record);
        let value = f64::from(excerpt.values()[0].unwrap());
        let member = key.member.unwrap();
        if key.variable == "TMP" {
            assert_eq!(value, 260.0 + f64::from(member));
        }
        if let Timing::Over(interval, Statistic::Sum) = key.timing {
            totals.push(Total {
                origin: member,
                interval,
                amount: value,
                error: excerpt.packing_error(),
            });
        }
    }
    assert_eq!(totals.len(), 3 * MEMBERS);
    for member in all {
        let amount = |start, end| {
            let period = Interval::new(hour(start), hour(end)).unwrap();
            amount_over(&member, period, &totals).map(|part| part.amount)
        };
        let unit = f64::from(member + 1);
        assert_eq!(amount(0, 3), Ok(0.25 * unit));
        assert_eq!(amount(3, 6), Ok(0.75 * unit));
        // The window has started anew.
        assert_eq!(amount(6, 9), Ok(0.5 * unit));
        assert!(amount(3, 9).is_err());
    }

    stand.site().asked.clear();
    assert_eq!(stand.load(9).known, report.new);
    assert!(stand.site().asked.is_empty());
}

#[test]
fn absent_and_mixed_up_members_are_named() {
    let stand = stand("gefs-absent", &[0, 3, 6]);
    let path = |member| {
        let run = RUN.parse().unwrap();
        GEFS025.paths(run, 3, Some(member)).0
    };
    // The files of the member 17 are late from +3 h on.
    let late = format!("/{}", path(17));
    let index = format!("{late}.idx");
    let file = stand.site().files.remove(&late).unwrap();
    let index_file = stand.site().files.remove(&index).unwrap();
    // The index promises the member 5, but one of the messages is of the member 6.
    let mut mixed = messages(5, 3, rain(5, 3));
    let (lines, _) = super::file(0, &mixed);
    mixed[1].member = Some(6);
    let (_, body) = super::file(0, &mixed);
    let wrong = format!("/{}", path(5));
    stand.site().files.insert(wrong.clone(), body);
    stand.site().files.insert(format!("{wrong}.idx"), lines);

    let report = stand.load(6);
    assert!(!report.is_complete() && report.stopped.is_none());
    assert_eq!(report.unpublished_from, [(Some(17), 3)].into());
    let [failure] = &report.failures[..] else {
        panic!("{report:?}");
    };
    assert_eq!(
        (failure.lead_h, failure.field.as_str()),
        (3, "TMP of member 5")
    );
    assert!(failure.reason.ends_with("another member"));
    let fields = stand.fields(RUN);
    let without =
        |absent: &[u16]| -> Vec<u16> { (0..31).filter(|one| !absent.contains(one)).collect() };
    assert_eq!(members(&fields, "TMP", at(3)), without(&[5, 17]));
    assert_eq!(members(&fields, "VGRD", at(3)), without(&[17]));

    // Only what is absent is asked for later.
    stand.site().files.insert(late, file);
    stand.site().files.insert(index, index_file);
    publish(&stand, 5, 3, &messages(5, 3, rain(5, 3)));
    stand.site().asked.clear();
    let report = stand.load(6);
    assert!(report.is_complete(), "{report:?}");
    // The member 17 has two more files at +3 and +6 h.
    assert_eq!(report.new, 1 + 2 * LATER);
    assert_eq!(stand.site().asked.len(), 2 + 2 * (1 + LATER));
    assert_eq!(members(&stand.fields(RUN), "TMP", at(3)), without(&[]));
}

#[test]
fn list_of_fields_is_that_of_the_specification() {
    let ours = specified(&GEFS025, Some(0));
    specified(&GEFS025, Some(7));
    let run: UtcSecond = RUN.parse().unwrap();
    let label = |one: &Variable| {
        let period = one.wanted(3)[0][0];
        let key = one.noaa_key(None, run, period);
        format!("{}:{}", key.parameter, key.level)
    };
    let labels: Vec<String> = GEFS025.variables.iter().map(label).collect();
    // Without the gusts of a moment, the forecast never reads them.
    let mut specified = ours["surface"].as_array().unwrap().clone();
    specified.retain(|one| one != "GUST:surface");
    assert_eq!(
        specified.len() + 1,
        ours["surface"].as_array().unwrap().len()
    );
    assert_eq!(serde_json::json!(specified), serde_json::json!(labels));
    let members = GEFS025.members.files();
    assert_eq!(ours["members"]["first"], members[0].unwrap());
    assert_eq!(ours["members"]["last"], members[30].unwrap());
    assert_eq!(members.len(), MEMBERS);
    assert_eq!(Family::of(&GEFS025.source.parse().unwrap()), None);

    // The real files have all of it.
    let index = fs::read(format!("{FIXTURES}fixtures/gefs072.idx")).unwrap();
    let index = Listing::Noaa(Index::noaa(&index, None).unwrap());
    let bytes = fs::read(format!("{FIXTURES}fixtures/gefs072.grib2")).unwrap();
    for variable in &GEFS025.variables {
        let periods = variable.wanted(72).concat();
        let wish = |member| wish_of(variable, Some(member), periods.clone());
        find(&GEFS025, &index, &wish(0), run).unwrap();
        assert!(find(&GEFS025, &index, &wish(1), run).is_err());
        if variable.name == "APCP" {
            let read = |member| cut(&bytes, area(), (&GEFS025, variable, member), run, &periods);
            assert_eq!(read(Some(0)).unwrap().period.start_h, 66);
            assert!(read(Some(1)).is_err() && read(None).is_err());
        }
    }
    // Only every second run is in the budget.
    let stand = Stand::empty("gefs-hours", &GEFS025);
    let wrong = stand.try_load("2026-12-29T06:00:00Z", 0);
    assert!(matches!(wrong, Err(LoadError::Run(12))));
}

/// Names of the variables that are kept of the first run.
fn kept(stand: &Stand) -> BTreeSet<String> {
    let fields = stand.fields(RUN).into_iter();
    fields.map(|one| one.record.key.variable).collect()
}

#[test]
fn run_is_whole_without_the_wind_of_its_members() {
    let stand = stand("gefs-windless", &[0, 3, 6]);
    let windless = || stand.loader_of(Arc::new(now), 6, Loader::without_wind);
    let run: UtcSecond = RUN.parse().unwrap();
    let plan = block_on(windless().plan(run)).unwrap().unwrap();
    assert_eq!(plan.fields.keys().collect::<Vec<_>>(), [&"APCP", &"TMP"]);
    let report = block_on(windless().load(run)).unwrap();
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.new, MEMBERS * (3 + 2));
    assert_eq!(
        kept(&stand),
        ["APCP", "HGT", "TMP"].map(str::to_owned).into()
    );

    // Neither setting asks for anything more, also after the wind is wanted again.
    stand.site().asked.clear();
    for set_up in [Loader::without_wind, |loader| loader] {
        let loader = stand.loader_of(Arc::new(now), 6, set_up);
        assert_eq!(block_on(loader.plan(run)).unwrap(), Some(Plan::default()));
        let report = block_on(loader.load(run)).unwrap();
        assert!(report.is_complete() && report.new == 0, "{report:?}");
    }
    assert!(stand.site().asked.is_empty());
}

/// The setting changes while the run is coming.
#[test]
fn wind_of_a_run_that_is_half_here_is_not_loaded_without_need() {
    let stand = stand("gefs-wind-off", &[0, 3]);
    let run: UtcSecond = RUN.parse().unwrap();
    assert!(!stand.load(6).is_complete());
    for member in 0..31 {
        publish(&stand, member, 6, &messages(member, 6, rain(member, 6)));
    }
    let loader = stand.loader_of(Arc::new(now), 6, Loader::without_wind);
    let report = block_on(loader.load(run)).unwrap();
    assert!(report.is_complete(), "{report:?}");
    let fields = stand.fields(RUN);
    assert_eq!(members(&fields, "TMP", at(6)).len(), MEMBERS);
    assert_eq!(members(&fields, "UGRD", at(3)).len(), MEMBERS);
    assert!(members(&fields, "UGRD", at(6)).is_empty());
}

/// A load that has stopped in the middle of its first files is not a run without wind.
#[test]
fn wind_that_has_not_come_yet_is_still_awaited() {
    let stand = Stand::empty("gefs-wind-late", &GEFS025);
    for member in 0..31 {
        let mut all = messages(member, 0, 0.0);
        if member < 4 {
            all.retain(|one| !["UGRD", "VGRD"].contains(&one.name));
            publish(&stand, member, 0, &all);
        }
    }
    let report = stand.load(0);
    assert_eq!((report.new, report.failures.len()), (4, 2 * 4));
    for member in 0..31 {
        publish(&stand, member, 0, &messages(member, 0, 0.0));
    }
    let report = stand.load(0);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(members(&stand.fields(RUN), "UGRD", at(0)).len(), MEMBERS);
}

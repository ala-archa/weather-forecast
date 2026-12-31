//! The temperature of whole outings after the last three weeks: J10 and J14 of the
//! addendum about weather windows.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;

use ala::core::{
    Chances, Drift, DriftWay, Loss, MEMBERS, Outing, PastError, Votes, Window, at_least, drifts,
};
use ala::domain::{
    Access, FieldKey, FieldRecord, Level, PhysicalKey, Sha256Digest, SourceUnit, SurfaceNode,
    Timing, UtcHour, UtcInstant, UtcSecond,
};
use ala::ingest::{
    Absence, DriftPlace, EnsembleId, Found, IFS_ENSEMBLE, IFS_GRID, Kept, OutingInputs,
    OutingQuantity, Refusal, Role, Row, Support, Truth, past_errors,
};
use ala::store::Available;

const DAY_S: i64 = 24 * 3600;

fn cutoff() -> UtcHour {
    "2026-11-16T12:00:00Z".parse().unwrap()
}

fn window(cutoff: UtcHour, days: u32) -> Window {
    Window::after(cutoff, days, 6, 12).unwrap()
}

fn before(time: UtcSecond, days: i64) -> UtcSecond {
    time.checked_add(-days * DAY_S).unwrap()
}

/// Errors of the first moment of the outing on the dates so many days before it.
fn first_errors(days: u32, dates: impl Iterator<Item = (i64, f64)>) -> Vec<PastError> {
    let time = window(cutoff(), days).moments()[0];
    dates
        .map(|(ago, error)| PastError {
            days,
            time: before(time, ago),
            error,
        })
        .collect()
}

fn first(days: u32, past: &[PastError]) -> Drift {
    let all = drifts(window(cutoff(), days), days, past);
    assert_eq!(all.len(), 5);
    assert!(
        all[1..]
            .iter()
            .all(|one| (one.dates, one.median) == (0, None))
    );
    all[0]
}

#[test]
fn j14_eight_dates_make_a_median_and_seven_do_not() {
    let values = [2.0, 8.0, 2.0, 8.0, 2.0, 8.0, 2.0, 8.0];
    let past = first_errors(1, (2..).zip(values));
    let whole = first(1, &past);
    assert_eq!((whole.dates, whole.is_history_short()), (8, false));
    assert_eq!(DriftWay::ALL.map(|way| whole.shift(way)), [0.0, 5.0, 2.5]);
    let short = first(1, &past[1..]);
    assert_eq!((short.dates, short.is_history_short()), (7, true));
    assert_eq!(DriftWay::ALL.map(|way| short.shift(way)), [0.0; 3]);
    let names = DriftWay::ALL.map(DriftWay::name);
    assert_eq!(names, ["raw", "t21", "half21"]);
}

#[test]
fn j14_history_is_21_dates_before_the_run() {
    for days in 1..=3 {
        let run = i64::from(days);
        // The date of the run, the 21 dates and the one before them.
        let past = first_errors(days, (run..=run + 22).map(|ago| (ago, ago as f64)));
        let drift = first(days, &past);
        assert_eq!((drift.dates, drift.median), (21, Some(run as f64 + 11.0)));
        // Gaps do not bring in older dates.
        let older = first_errors(days, (run + 15..run + 40).map(|ago| (ago, 1.0)));
        assert_eq!(first(days, &older).dates, 7);
        assert!(first(days, &older).is_history_short());
    }
}

#[test]
fn j14_other_hours_leads_and_doubtful_dates_do_not_take_part() {
    let good = first_errors(1, (2..10).map(|ago| (ago, 4.0)));
    assert_eq!(first(1, &good).median, Some(4.0));
    let mut other_lead = good.clone();
    other_lead[0].days = 2;
    let mut other_hour = good.clone();
    other_hour[0].time = other_hour[0].time.checked_add(3600).unwrap();
    let mut damaged = good.clone();
    damaged[0].error = f64::NAN;
    let mut twice = good.clone();
    twice.push(good[0]);
    for past in [other_lead, other_hour, damaged, twice] {
        let drift = first(1, &past);
        assert_eq!((drift.dates, drift.median), (7, None));
    }
    // Every hour has its own history.
    let mut later = good.clone();
    for one in &mut later {
        one.time = one.time.checked_add(3 * 3600).unwrap();
    }
    let counts: Vec<_> = drifts(window(cutoff(), 1), 1, &later)
        .iter()
        .map(|one| one.dates)
        .collect();
    assert_eq!(counts, [0, 8, 0, 0, 0]);
}

fn outing(temperature: impl Fn(u8) -> Vec<f64>) -> Outing {
    let same = |value: f64| Ok(vec![vec![value; 4]; usize::from(MEMBERS)]);
    Outing {
        window: window(cutoff(), 1),
        temperature: Ok((0..MEMBERS).map(temperature).collect()),
        gust: same(5.0),
        water: same(0.0),
    }
}

/// The coldest hour of a member may be another one after the shift.
#[test]
fn members_are_shifted_before_their_coldest_hour_is_looked_for() {
    let raw = outing(|member| {
        let last = if member < 10 { -9.0 } else { -7.0 };
        vec![-9.5, -5.0, -5.0, -5.0, last]
    });
    assert_eq!(Chances::of(&raw).cold.map(Votes::count), Some(0));
    let moments = raw.window.moments();
    let medians = [3.0, 0.0, 0.0, 0.0, -2.0].map(Some);
    let drifts: Vec<_> = moments
        .iter()
        .zip(medians)
        .map(|(&time, median)| Drift {
            time,
            median,
            dates: 21,
        })
        .collect();
    let cold = |way| {
        let outing = raw.with_drift(0.0, &drifts, way).unwrap();
        assert_eq!((&outing.gust, &outing.water), (&raw.gust, &raw.water));
        Chances::of(&outing).cold.map(Votes::count)
    };
    // Exactly -10 is cold.
    assert_eq!(DriftWay::ALL.map(cold), [Some(0), Some(10), Some(10)]);
    let lifted = raw.with_drift(-0.5, &drifts, DriftWay::Raw).unwrap();
    assert_eq!(lifted.temperature.unwrap()[50][..2], [-10.0, -5.5]);

    let mut other = drifts.clone();
    other[0].time = moments[1];
    for wrong in [&other[..], &drifts[..4], &[]] {
        assert_eq!(raw.with_drift(0.0, wrong, DriftWay::Raw), None);
    }
    let mut lost = raw.clone();
    lost.temperature = Err(vec![Loss::Absent(3, moments[0])]);
    assert_eq!(lost.with_drift(0.0, &drifts, DriftWay::T21), Some(lost));
}

fn node(surface_m: Option<f64>) -> SurfaceNode {
    SurfaceNode {
        index: 2,
        lat: 42.5,
        lon: 74.5,
        surface_m,
    }
}

#[test]
fn j14_only_the_hut_is_lifted() {
    let high = node(Some(3618.0));
    let lift = DriftPlace::Hut.lift(&high).unwrap();
    assert!((lift - 1.612).abs() < 1e-12);
    assert_eq!(DriftPlace::Adygene.lift(&high), Some(0.0));
    assert_eq!(DriftPlace::Hut.lift(&node(None)), None);
    assert_eq!(DriftPlace::Adygene.lift(&node(None)), Some(0.0));
}

fn key(member: u8, run: UtcSecond, time: UtcSecond) -> FieldKey {
    FieldKey {
        source: IFS_ENSEMBLE.parse().unwrap(),
        access: Access::NativeGrib,
        grid: IFS_GRID.to_owned(),
        place: Sha256Digest::of(b"place"),
        run,
        member: Some(member.into()),
        variable: "2t".to_owned(),
        level: Level::AboveGroundM(2),
        timing: Timing::Instant(time),
    }
}

/// A set made so many days before our cutoff. The mean of its members is the number of
/// days, that of our own set is nothing.
fn kept(ago: i64) -> Kept {
    let start = before(cutoff().start(), ago);
    let cutoff = UtcHour::try_from(start).unwrap();
    let run = start.checked_add(-12 * 3600).unwrap();
    let ready_at = UtcInstant::from(start);
    let (mut supports, mut rows) = (Vec::new(), Vec::new());
    for days in 1..=3 {
        for time in window(cutoff, days).moments() {
            let timing = Timing::Instant(time);
            supports.push(Support {
                days,
                is_reserve: false,
                quantity: OutingQuantity::Temperature,
                target: timing,
                role: Role::Instant,
                timing,
            });
            rows.extend((0..MEMBERS).map(|member| Row {
                member,
                quantity: OutingQuantity::Temperature,
                key: PhysicalKey {
                    field: key(member, run, time),
                    node: 2,
                },
                found: Ok(Found {
                    revision: 1,
                    received_at: ready_at,
                    ready_at,
                    sha256: Sha256Digest::of(b"field"),
                    parser: "test".to_owned(),
                    original: 0.0,
                    value: ago as f64 + f64::from(member) - 25.0,
                    error: 0.0,
                }),
            }));
        }
    }
    Kept {
        id: Sha256Digest::of(b"set"),
        snapshot: Sha256Digest::of(b"snapshot"),
        frozen_at: ready_at.shifted(300).unwrap(),
        inputs: OutingInputs {
            cutoff,
            id: EnsembleId {
                run,
                geometry: Sha256Digest::of(b"geometry"),
                node: 2,
            },
            surface: node(Some(3618.0)),
            supports,
            rows,
        },
    }
}

fn truth(point: &str, time: UtcSecond) -> Truth {
    let time = UtcInstant::from(time);
    Truth {
        point: point.to_owned(),
        version: Sha256Digest::of(b"point"),
        since: None,
        until: time,
        value: Ok(100.0),
        observed_at: Some(time),
        ready_at: Some(time.shifted(900).unwrap()),
        is_repeat: false,
    }
}

/// Every three hours of the last thirty days.
fn truths(point: &str) -> Vec<Truth> {
    let last = cutoff().start();
    (0..240)
        .map(|number| truth(point, last.checked_add(-number * 3 * 3600).unwrap()))
        .collect()
}

#[test]
fn earlier_sets_meet_what_was_measured_later() {
    let past: Vec<_> = (1..=26).map(kept).collect();
    let now = kept(0).inputs;
    let known = truths("isoc/Adygene");
    let errors = past_errors(&now, DriftPlace::Adygene, &past, &known, &[]);
    for days in 1..=3 {
        let found = drifts(window(cutoff(), days), days, &errors);
        // The set for the date before the run was made `days + 1` days ago.
        let median = 100.0 - (f64::from(days) + 11.0);
        for one in found {
            assert_eq!((one.dates, one.median), (21, Some(median)), "{days}");
        }
    }
    assert!(past_errors(&now, DriftPlace::Hut, &past, &known, &[]).is_empty());
    let of_hut = past_errors(&now, DriftPlace::Hut, &past, &truths("hut"), &[]);
    assert_eq!(of_hut.len(), errors.len());
    let pairs = of_hut.iter().zip(&errors);
    assert!(pairs.clone().all(|(hut, other)| hut.time == other.time));
    assert!(
        pairs
            .map(|(hut, other)| other.error - hut.error)
            .all(|lift| (lift - 1.612).abs() < 1e-9)
    );
}

/// How many dates the first moment of the first day has, out of eight.
fn dates(change: impl FnOnce(&mut Vec<Kept>, &mut Vec<Truth>, &mut Vec<Available>)) -> usize {
    let now = kept(0).inputs;
    let mut past: Vec<_> = (2..10).map(kept).collect();
    let mut known = truths("isoc/Adygene");
    let mut fields = Vec::new();
    change(&mut past, &mut known, &mut fields);
    let errors = past_errors(&now, DriftPlace::Adygene, &past, &known, &fields);
    drifts(window(cutoff(), 1), 1, &errors)[0].dates
}

/// The measurement for the set of the first of the eight dates.
fn first_truth(truths: &mut [Truth]) -> &mut Truth {
    let time = before(window(cutoff(), 1).moments()[0], 2).into();
    truths.iter_mut().find(|one| one.until == time).unwrap()
}

#[test]
fn j14_withdrawn_or_late_parts_take_their_date_away() {
    assert_eq!(dates(|_, _, _| {}), 8);
    // The last revision of the measurement is bad, whatever it was before.
    assert_eq!(
        dates(|_, truths, _| first_truth(truths).value = Err(Refusal::Invalid)),
        7
    );
    let late = UtcInstant::from(cutoff().start()).shifted(1);
    assert_eq!(
        dates(|_, truths, _| first_truth(truths).ready_at = late.ok()),
        7
    );
    // The clock of the station says that it was made before the forecast.
    assert_eq!(
        dates(|past, truths, _| first_truth(truths).observed_at = Some(past[0].frozen_at)),
        7
    );
    assert_eq!(
        dates(|_, truths, _| {
            let again = first_truth(truths).clone();
            truths.push(again);
        }),
        7
    );
    // The set was not written down in time, or not all of its members are there.
    assert_eq!(
        dates(|past, _, _| past[0].frozen_at = past[0].frozen_at.shifted(181).unwrap()),
        7
    );
    assert_eq!(
        dates(|past, _, _| past[0].inputs.rows[7].found = Err(Absence::Missing)),
        7
    );
    // One of its fields is not good any more. Another version of a good one is nothing.
    let field = |past: &[Kept], rejection: Option<&str>| {
        let key = past[0].inputs.rows[7].key.field.clone();
        let time = past[0].frozen_at;
        Available {
            record: FieldRecord {
                key,
                geometry: Sha256Digest::of(b"geometry"),
                unit: SourceUnit::Kelvin,
                model_version: None,
                parser: "test".to_owned(),
                uri: "https://example.org/t".to_owned(),
                published_at: None,
                first_seen: time,
                received_at: time,
                decoded_at: time,
                sha256: Sha256Digest::of(b"field"),
                bytes: 1,
                rejection: rejection.map(str::to_owned),
            },
            revision: 2,
            ready_at: time,
        }
    };
    assert_eq!(
        dates(|past, _, fields| fields.push(field(past, Some("withdrawn")))),
        7
    );
    assert_eq!(dates(|past, _, fields| fields.push(field(past, None))), 8);
}

#[test]
fn sets_of_another_kind_are_another_history() {
    assert_eq!(dates(|past, _, _| past[0].inputs.id.node = 1), 7);
    assert_eq!(
        dates(|past, _, _| past[0].inputs.id.geometry = Sha256Digest::of(b"other")),
        7
    );
    // The run is six hours older at its cutoff.
    assert_eq!(
        dates(|past, _, _| {
            let id = &mut past[0].inputs.id;
            id.run = id.run.checked_add(-6 * 3600).unwrap();
        }),
        7
    );
}

/// An hour may still get a better measurement, so it does not count at its own time.
#[test]
fn hour_that_is_not_over_does_not_count() {
    let now = kept(0).inputs;
    let last = cutoff().start();
    let mut early = truth("isoc/Adygene", last);
    early.ready_at = early.observed_at;
    let errors = past_errors(&now, DriftPlace::Adygene, &[kept(1)], &[early], &[]);
    assert_eq!(errors, []);
    let before = truth("isoc/Adygene", last.checked_add(-3 * 3600).unwrap());
    let errors = past_errors(&now, DriftPlace::Adygene, &[kept(1)], &[before], &[]);
    assert_eq!(errors.len(), 1);
}

type Table = Vec<BTreeMap<String, String>>;

/// Read here only for counting, the numbers themselves stay out of messages.
fn table(name: &str) -> Table {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../doc/ala-archa-spec-v1.3.1-weather-windows/reference/"
    );
    let text = fs::read_to_string(format!("{path}{name}")).unwrap();
    let mut lines = text.lines().map(|line| line.split(',').map(str::to_owned));
    let names: Vec<String> = lines.next().unwrap().collect();
    lines
        .map(|line| names.iter().cloned().zip(line).collect())
        .collect()
}

fn numbers(row: &BTreeMap<String, String>, name: &str, count: usize) -> Vec<Option<f64>> {
    (0..count)
        .map(|place| row[&format!("{name}{place}")].parse().ok())
        .collect()
}

fn known(row: &BTreeMap<String, String>, name: &str, count: usize) -> Vec<f64> {
    let all: Option<Vec<_>> = numbers(row, name, count).into_iter().collect();
    all.unwrap()
}

struct Day {
    temperature: Vec<Option<f64>>,
    /// Wind or cold at Adygene.
    is_bad: Option<bool>,
    is_full: bool,
}

struct Archive {
    outings: BTreeMap<(String, u32), Outing>,
    days: BTreeMap<String, Day>,
}

impl Archive {
    /// A key that is there twice, or a member that is absent, is an error.
    fn new(members: &Table, observations: &Table) -> Self {
        let mut rows = BTreeMap::new();
        for row in members {
            let number = |name: &str| row[name].parse::<u32>().unwrap();
            let key = (row["t"].clone(), number("d"), number("member"));
            assert!(rows.insert(key, row).is_none());
        }
        let mut outings = BTreeMap::new();
        for ((date, days, member), row) in rows {
            let init: UtcSecond = format!("{}T00:00:00Z", &row["init"][..10]).parse().unwrap();
            let cutoff = UtcHour::try_from(init.checked_add(12 * 3600).unwrap()).unwrap();
            let empty = || Outing {
                window: window(cutoff, days),
                temperature: Ok(Vec::new()),
                gust: Ok(Vec::new()),
                water: Ok(Vec::new()),
            };
            let outing = outings.entry((date, days)).or_insert_with(empty);
            let flow = known(row, "prate", 4);
            let water = flow.iter().map(|one| one * 10_800.0).collect();
            outing
                .temperature
                .as_mut()
                .unwrap()
                .push(known(row, "t", 5));
            outing.gust.as_mut().unwrap().push(known(row, "w", 4));
            outing.water.as_mut().unwrap().push(water);
            assert_eq!(outing.gust.as_ref().unwrap().len(), member as usize + 1);
        }
        let day = |row: &BTreeMap<String, String>| {
            let temperature = numbers(row, "c", 5);
            let gust = numbers(row, "gust", 12);
            let met = |values: &[Option<f64>], is_it: &dyn Fn(f64) -> bool| {
                let answers: Vec<_> = values.iter().map(|one| one.map(is_it)).collect();
                at_least(1, &answers)
            };
            let cold = met(&temperature, &|value| value <= -10.0);
            let wind = met(&gust, &|value| value >= 15.0);
            Day {
                is_bad: at_least(1, &[wind, cold]),
                is_full: temperature.iter().chain(&gust).all(Option::is_some),
                temperature,
            }
        };
        let days = observations.iter().map(|row| (row["t"].clone(), day(row)));
        Self {
            outings,
            days: days.collect(),
        }
    }

    fn drifts(&self) -> BTreeMap<(String, u32), Vec<Drift>> {
        let mut past = Vec::new();
        for ((date, days), outing) in &self.outings {
            let members = outing.temperature.as_ref().unwrap();
            for (slot, time) in outing.window.moments().into_iter().enumerate() {
                let Some(measured) = self.days[date].temperature[slot] else {
                    continue;
                };
                let sum: f64 = members.iter().map(|member| member[slot]).sum();
                past.push(PastError {
                    days: *days,
                    time,
                    error: measured - sum / f64::from(MEMBERS),
                });
            }
        }
        let outings = self.outings.iter();
        outings
            .map(|(key, one)| (key.clone(), drifts(one.window, key.1, &past)))
            .collect()
    }

    /// Hits, false alarms, misses and quiet days of the next day, and the Brier score.
    fn score(&self, way: DriftWay, is_ours: impl Fn(&str) -> bool) -> ([usize; 4], f64) {
        let drifts = self.drifts();
        let (mut counts, mut sum) = ([0; 4], 0.0);
        for (date, day) in self
            .days
            .iter()
            .filter(|(date, day)| day.is_full && is_ours(date))
        {
            let key = (date.clone(), 1);
            let share = share(&self.outings[&key], &drifts[&key], way);
            let is_bad = day.is_bad.unwrap();
            counts[usize::from(!is_bad) + 2 * usize::from(!is_alert(share))] += 1;
            sum += (share - f64::from(u8::from(is_bad))).powi(2);
        }
        (counts, sum / counts.iter().sum::<usize>() as f64)
    }
}

fn share(outing: &Outing, drifts: &[Drift], way: DriftWay) -> f64 {
    let outing = outing.with_drift(0.0, drifts, way).unwrap();
    Chances::of(&outing).wind_or_cold.unwrap().share()
}

fn is_alert(share: f64) -> bool {
    share >= 0.2 - 1e-12
}

fn is_near(one: f64, other: f64) -> bool {
    (one - other).abs() < 1e-7
}

const RAW: ([usize; 4], f64) = ([43, 36, 2, 41], 0.213_886_84);
const T21: ([usize; 4], f64) = ([40, 18, 5, 59], 0.119_459_10);
/// These two were counted by another program.
const HALF21: ([usize; 4], f64) = ([43, 25, 2, 52], 0.132_326_15);
const T21_WITH_HISTORY: ([usize; 4], f64) = ([40, 17, 5, 51], 0.128_099_13);

fn is_same((counts, score): ([usize; 4], f64), expected: ([usize; 4], f64)) -> bool {
    counts == expected.0 && is_near(score, expected.1)
}

/// The archive of 130 days. Only counts are checked, so that a failure does not print the
/// measurements.
#[test]
fn j10_archive_gives_the_same_local_scores() {
    let (members, observations) = (table("members.csv"), table("obs.csv"));
    assert_eq!((members.len(), observations.len()), (19_890, 130));
    let archive = Archive::new(&members, &observations);
    let drifts = archive.drifts();
    let expected = table("probabilities.csv");
    let agreed = expected.iter().filter(|row| {
        let key = (row["t"].clone(), row["d"].parse().unwrap());
        let (outing, drifts) = (&archive.outings[&key], &drifts[&key]);
        let near = |name: &str, value: f64| is_near(row[name].parse().unwrap(), value);
        let cold = |way| {
            let outing = outing.with_drift(0.0, drifts, way).unwrap();
            Chances::of(&outing).cold.unwrap().share()
        };
        near("pWC", share(outing, drifts, DriftWay::Raw))
            && near("aWC", share(outing, drifts, DriftWay::T21))
            && near("pC", cold(DriftWay::Raw))
            && near("aC", cold(DriftWay::T21))
    });
    assert_eq!((agreed.count(), expected.len()), (390, 390));

    let all = |_: &str| true;
    assert!(is_same(archive.score(DriftWay::Raw, all), RAW));
    assert!(is_same(archive.score(DriftWay::T21, all), T21));
    assert!(is_same(archive.score(DriftWay::Half21, all), HALF21));
    let is_short = |date: &str| {
        let drifts = &drifts[&(date.to_owned(), 1)];
        drifts.iter().any(Drift::is_history_short)
    };
    assert_eq!(archive.days.keys().filter(|date| is_short(date)).count(), 9);
    let warm = archive.score(DriftWay::T21, |date| !is_short(date));
    assert!(is_same(warm, T21_WITH_HISTORY));

    // The other order of the rows is the same archive.
    let reversed = |table: &Table| table.iter().rev().cloned().collect();
    let turned = Archive::new(&reversed(&members), &reversed(&observations));
    assert!(is_same(turned.score(DriftWay::T21, all), T21));
}

/// The days without the marks of the lower station are not lost here: an error of the
/// temperature on one of them is seen.
#[test]
fn j10_days_without_the_marks_of_rain_count() {
    let expected = table("probabilities.csv");
    let without = |row: &&BTreeMap<String, String>| {
        row["d"] == "1" && row["local"] == "True" && row["regional"] != "True"
    };
    let (members, mut observations) = (table("members.csv"), table("obs.csv"));
    let archive = Archive::new(&members, &observations);
    let days: Vec<_> = expected
        .iter()
        .filter(without)
        .map(|row| &row["t"])
        .collect();
    let bad = days
        .iter()
        .filter(|date| archive.days[**date].is_bad == Some(true));
    assert_eq!((days.len(), bad.count()), (21, 18));

    let is_it = |date: &str| date.starts_with("2026-12-07");
    assert!(days.iter().any(|date| is_it(date)));
    let row = observations
        .iter_mut()
        .find(|row| is_it(&row["t"]))
        .unwrap();
    for slot in 0..5 {
        row.insert(format!("c{slot}"), "0".to_owned());
    }
    let broken = Archive::new(&members, &observations);
    for (way, expected) in [(DriftWay::Raw, RAW), (DriftWay::T21, T21)] {
        assert!(!is_same(broken.score(way, |_| true), expected));
    }
}

/// How many more hits a variant may have, whatever the unknown days really were.
#[test]
fn j10_bounds_of_the_change_of_the_hits() {
    let archive = Archive::new(&table("members.csv"), &table("obs.csv"));
    let drifts = archive.drifts();
    let bounds = |way: DriftWay| {
        let (mut low, mut high) = (0, 0);
        for (date, day) in &archive.days {
            let key = (date.clone(), 1);
            let signal =
                |way| i32::from(is_alert(share(&archive.outings[&key], &drifts[&key], way)));
            let change = signal(way) - signal(DriftWay::Raw);
            let (least, most) = match day.is_bad {
                Some(true) => (change, change),
                Some(false) => (0, 0),
                None => (change.min(0), change.max(0)),
            };
            low += least;
            high += most;
        }
        [low, high]
    };
    assert_eq!(bounds(DriftWay::T21), [-5, -3]);
    assert_eq!(bounds(DriftWay::Half21), [-1, 0]);
}

use std::cell::Cell;
use std::collections::BTreeMap;

use ala::config::{load_valley, load_window_eval};
use ala::core::MEMBERS;
use ala::domain::{
    Access, FieldKey, FieldRecord, HeightCorrection, Interval, Level, Origin, Quality, SourceUnit,
    Statistic, SurfaceNode,
};
use ala::ingest::isoc::{Quantity, STREAMS};
use ala::ingest::{Excerpt, IFS_GRID};
use ala::store::{Chosen, Fixed, Ledger, OutingChoice, OutingForecast, Phase, StationAnswer};

use super::*;

mod rain;

const EVENING: &str = "2026-12-29T12:00:00Z";
const HOUR_S: i64 = 3600;
const DAY_S: i64 = 24 * HOUR_S;

fn hour(text: &str) -> UtcHour {
    text.parse().unwrap()
}

fn at(cutoff: UtcHour, seconds: i64) -> UtcInstant {
    cutoff.start().checked_add(seconds).unwrap().into()
}

fn days_after(cutoff: UtcHour, days: i64) -> UtcHour {
    cutoff.checked_add(days * 24).unwrap()
}

/// Values of a member: the gust of three hours by the lead of their end, the temperature
/// by its own lead.
struct Weather {
    gust: fn(u8, i64) -> f64,
    celsius: fn(u8, i64) -> f64,
    /// Of the maximum in hours.
    gust_h: i64,
    /// Of three hours, from the first outing on.
    water_mm: f64,
}

/// Tomorrow morning ten members have wind, and in the evening other eleven have cold. The
/// day after three have wind, and nobody has anything on the third.
const CHANGING: Weather = Weather {
    gust: |member, lead| match lead {
        27 if member < 10 => 16.0,
        51 if member < 3 => 15.0,
        _ => 5.0,
    },
    celsius: |member, lead| {
        if lead == 36 && member >= 40 {
            -10.0
        } else {
            -5.0
        }
    },
    gust_h: 3,
    water_mm: 0.0,
};

struct Stand {
    config: Loaded<ValleySettings>,
    catalog: Catalog,
    store: SnapshotStore,
    settings: WindowEval,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.config.node.root);
    }
}

impl Stand {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config"));
        let mut config = load_valley(
            &dir.join("weather-forecast-project.yaml"),
            &dir.join("weather-forecast-valley.yaml"),
        )
        .unwrap();
        let root = format!("valley-outings-{}-{name}", std::process::id());
        let root = std::env::temp_dir().join(root);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        config.node.root.clone_from(&root);
        Self {
            catalog: Catalog::open(&root, config.node.mode).unwrap(),
            store: SnapshotStore::open(&root, config.node.mode).unwrap(),
            settings: load_window_eval(&dir.join("weather-forecast-window-eval.yaml"))
                .unwrap()
                .0,
            config,
        }
    }

    fn worker(&self) -> Worker {
        let digest = Sha256Digest::of(b"settings");
        Worker::new(&self.config, (self.settings.clone(), digest))
    }

    /// The run of 00 UTC of that day with everything that the outings need.
    fn put(&mut self, cutoff: UtcHour, weather: &Weather) {
        let ready = at(cutoff, -4 * HOUR_S);
        self.put_part(cutoff, weather, 0..MEMBERS, &|_| true, ready);
    }

    fn put_part(
        &mut self,
        cutoff: UtcHour,
        weather: &Weather,
        members: std::ops::Range<u8>,
        is_wanted: &dyn Fn(&str) -> bool,
        ready: UtcInstant,
    ) {
        let node = |index, lon| SurfaceNode {
            index,
            lat: NODE[0],
            lon,
            surface_m: Some(3618.0),
        };
        let nodes = vec![node(7, NODE[1]), node(8, NODE[1] + 0.25)];
        let geometry = Geometry::new(nodes, HeightCorrection::None).unwrap();
        self.catalog.put_geometry(&geometry).unwrap();
        let run = cutoff.start().checked_add(-12 * HOUR_S).unwrap();
        let lead = |hours: i64| run.checked_add(hours * HOUR_S).unwrap();
        let over = |from, to, statistic| {
            Timing::Over(Interval::new(lead(from), lead(to)).unwrap(), statistic)
        };
        let mut records = Vec::new();
        for member in members {
            let mut put = |variable: &str, level, timing, unit, value: f64| {
                if !is_wanted(variable) {
                    return;
                }
                // The other node is always quiet and warm.
                let values = vec![Some(value as f32), Some(1.0)];
                let contents = Excerpt::new(0.0, values).unwrap().encode().unwrap();
                records.push(FieldRecord {
                    key: FieldKey {
                        source: IFS_ENSEMBLE.parse().unwrap(),
                        access: Access::NativeGrib,
                        grid: IFS_GRID.to_owned(),
                        place: geometry.place(),
                        run,
                        member: Some(member.into()),
                        variable: variable.to_owned(),
                        level,
                        timing,
                    },
                    geometry: geometry.id(),
                    unit,
                    model_version: None,
                    parser: "test-1".to_owned(),
                    uri: "https://example.org/e".to_owned(),
                    published_at: None,
                    first_seen: ready,
                    received_at: ready,
                    decoded_at: ready,
                    sha256: self.store.put_object(&contents).unwrap(),
                    bytes: contents.len() as u64,
                    rejection: None,
                });
            };
            for hours in (24..=84).step_by(3) {
                let kelvin = (weather.celsius)(member, hours) + 273.15;
                let (above, unit) = (Level::AboveGroundM(2), SourceUnit::Kelvin);
                put("2t", above, Timing::Instant(lead(hours)), unit, kelvin);
                let block = over(hours - weather.gust_h, hours, Statistic::Max);
                let (above, unit) = (Level::AboveGroundM(10), SourceUnit::MetrePerSecond);
                put("10fg", above, block, unit, (weather.gust)(member, hours));
                let sum = over(0, hours, Statistic::Sum);
                let water = weather.water_mm / 1000.0 * ((hours - 24) / 3) as f64;
                put("tp", Level::Surface, sum, SourceUnit::MetreOfWater, water);
            }
        }
        self.catalog
            .admit(Origin::Live, &records, || Some(ready))
            .unwrap();
    }

    /// Closes an hour as the server does. Returns what the thread is given.
    fn close(&self, cutoff: UtcHour) -> Closed {
        let (root, mode) = (&self.config.node.root, self.config.node.mode);
        self.catalog.close(cutoff).unwrap();
        Stations::open(root, mode).unwrap().close(cutoff).unwrap();
        let mut ledger = Ledger::new(mode);
        ledger.advance(cutoff.start().into()).unwrap();
        self.store.put_object(&self.config.project_bytes).unwrap();
        let snapshot = ledger.snapshot(cutoff, self.config.snapshot_context());
        (cutoff, self.store.save(&snapshot.unwrap()).unwrap())
    }

    /// The same when the evening has to be calculated.
    fn fix(&self, cutoff: UtcHour, seconds: i64) -> Count {
        let (evening, count) = self.evening(cutoff, seconds).unwrap();
        assert_eq!(evening, cutoff);
        count.unwrap()
    }

    /// The whole evening, so many seconds after its cutoff.
    fn evening(&self, cutoff: UtcHour, seconds: i64) -> Option<Outcome> {
        let closed = self.close(cutoff);
        let now = || Some(at(cutoff, seconds));
        self.worker().catch_up(closed, now).unwrap()
    }

    fn entries(&self, cutoff: UtcHour) -> Vec<Fixed> {
        let log = OutingLog::open(&self.config.node.root.join(DIRECTORY)).unwrap();
        log.read(cutoff).unwrap()
    }

    fn forecasts(&self, cutoff: UtcHour) -> Vec<OutingForecast> {
        let entries = self.entries(cutoff).into_iter();
        entries
            .filter_map(|one| match one.entry {
                OutingEntry::Forecast(one) => Some(one),
                _ => None,
            })
            .collect()
    }

    /// Shares of the event by the day and the first and last hour UTC of the part.
    fn shares(
        &self,
        cutoff: UtcHour,
        way: &str,
        event: &str,
    ) -> BTreeMap<(u32, i64, i64), Option<u8>> {
        let found = self.forecasts(cutoff).into_iter().filter(|one| {
            one.target.candidate == format!("ifs_ens025/{way}")
                && one.target.event == format!("{event}/w15-c10-1")
                && one.target.window.duration_s() == 12 * HOUR_S
        });
        let hour = |time: UtcSecond| (time.unix() - cutoff.start().unix()) / HOUR_S;
        let key = |one: &OutingForecast| {
            let part = one.target.part;
            (one.days, hour(part.start()), hour(part.end()))
        };
        found
            .map(|one| {
                let share = one.votes.map(|votes| f64::from(votes) / 51.0);
                assert_eq!(one.share.clone().ok(), share);
                (key(&one), one.votes)
            })
            .collect()
    }

    fn choice(
        &self,
        cutoff: UtcHour,
        way: &str,
        policy: &str,
        phase: Phase,
    ) -> Option<OutingChoice> {
        let mut found = self
            .entries(cutoff)
            .into_iter()
            .filter_map(|one| match one.entry {
                OutingEntry::Choice(one) => Some(one),
                _ => None,
            })
            .filter(|one| {
                one.candidate == format!("ifs_ens025/{way}")
                    && (one.policy.as_str(), one.phase) == (policy, phase)
            });
        let first = found.next();
        assert!(found.next().is_none());
        first
    }

    fn chosen(&self, cutoff: UtcHour, way: &str, policy: &str) -> Chosen {
        let choice = self.choice(cutoff, way, policy, Phase::First);
        choice.unwrap().chosen
    }

    fn basis(&self, cutoff: UtcHour) -> Result<Basis, String> {
        let evenings = self
            .entries(cutoff)
            .into_iter()
            .filter_map(|one| match one.entry {
                OutingEntry::Evening(one) => Some(one),
                _ => None,
            });
        let evenings: Vec<_> = evenings.collect();
        assert_eq!(evenings.len(), 1);
        evenings[0].basis.clone()
    }
}

/// 00 UTC so many days after the evening, six in the morning at the hut.
fn date(cutoff: UtcHour, days: i64) -> UtcSecond {
    let start = cutoff.start().checked_add(-12 * HOUR_S + days * DAY_S);
    start.unwrap()
}

#[test]
fn evening_has_wind_and_cold_of_every_date_and_part() {
    let mut stand = Stand::new("whole");
    let cutoff = hour(EVENING);
    stand.put(cutoff, &CHANGING);
    let Some((evening, Ok(count))) = stand.evening(cutoff, 240) else {
        panic!("nothing was done");
    };
    assert_eq!(evening, cutoff);
    // Five events in 5, 5 and 3 parts for each of three ways, and four of the region.
    assert_eq!(count.new, 3 * 5 * 13 + 3 * 4);
    assert_eq!(count.without_share, 3 * 4);
    let expected = |values: [u8; 9]| {
        let parts = [(1, 12), (2, 36), (3, 60)];
        let parts = parts.into_iter().flat_map(|(days, start)| {
            [(0, 12), (0, 6), (6, 12)].map(|(from, to)| (days, start + from, start + to))
        });
        parts.zip(values.map(Some)).collect::<BTreeMap<_, _>>()
    };
    for way in ["raw", "t21", "half21"] {
        let shares = |event| stand.shares(cutoff, way, event);
        assert_eq!(shares("wind"), expected([10, 10, 0, 3, 3, 0, 0, 0, 0]));
        assert_eq!(shares("cold"), expected([11, 0, 11, 0, 0, 0, 0, 0, 0]));
        let either = [21, 10, 11, 3, 3, 0, 0, 0, 0];
        assert_eq!(shares("wind_or_cold"), expected(either));
        assert_eq!(shares("wind_and_cold"), expected([0; 9]));
    }
    // A part belongs to its own outing, the evening to the long one.
    let evening = stand.forecasts(cutoff).into_iter().find(|one| {
        one.target.part == Interval::new(at_h(cutoff, 24), at_h(cutoff, 30)).unwrap()
            && one.target.event.starts_with("wind/")
    });
    let evening = evening.unwrap();
    assert_eq!(evening.target.window.end(), at_h(cutoff, 30));
    assert_eq!(evening.share, Ok(0.0));

    assert_eq!(
        stand.chosen(cutoff, "raw", "move_by_0.10"),
        Chosen::Date(date(cutoff, 3))
    );
    assert_eq!(
        stand.chosen(cutoff, "raw", "least_up_to_0.20"),
        Chosen::Date(date(cutoff, 3))
    );
    // The mean of the highest gusts and of the lowest temperatures.
    assert_eq!(
        stand.chosen(cutoff, "raw", "least_gust"),
        Chosen::Date(date(cutoff, 3))
    );
    assert_eq!(
        stand.chosen(cutoff, "raw", "least_cold"),
        Chosen::Date(date(cutoff, 2))
    );
    let entries = stand.entries(cutoff);
    assert!(entries.iter().all(|one| one.frozen_at == at(cutoff, 240)));
    assert!(matches!(
        entries.last().unwrap().entry,
        OutingEntry::Evening(_)
    ));
    let basis = stand.basis(cutoff).unwrap();
    assert_eq!(basis.run, date(cutoff, 0));

    // Neither a repeat nor another thread changes anything.
    assert_eq!(stand.evening(cutoff, 300), None);
    assert_eq!(stand.entries(cutoff), entries);
}

fn at_h(cutoff: UtcHour, hours: i64) -> UtcSecond {
    cutoff.start().checked_add(hours * HOUR_S).unwrap()
}

/// The rain is not known without a calibration. It is not a dry day.
#[test]
fn rain_without_a_calibration_is_not_zero() {
    let mut stand = Stand::new("region");
    let cutoff = hour(EVENING);
    stand.put(cutoff, &CHANGING);
    stand.fix(cutoff, 60);
    let reasons = |stand: &Stand, cutoff| {
        let found = stand.forecasts(cutoff).into_iter();
        let found = found.filter(|one| one.target.candidate == REGION_NAME);
        found
            .map(|one| {
                assert_eq!((one.votes, one.mean), (None, None));
                one.share.unwrap_err()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(reasons(&stand, cutoff), ["no calibration is chosen"; 12]);
    stand.settings.experiment.region_fit_id = Some("fit-7".to_owned());
    let next = days_after(cutoff, 1);
    stand.put(next, &CHANGING);
    stand.fix(next, 60);
    assert!(
        reasons(&stand, next)
            .iter()
            .all(|one| one.starts_with("no_fit: "))
    );
    assert_eq!(
        stand.shares(next, "raw", "wind")[&(1, 12, 24)],
        Some(10),
        "the others do not need it"
    );
}

const REGION_NAME: &str = "ifs_ens025/wcr21";

/// As the ensemble really is now: the maximum of one hour out of three.
#[test]
fn unknown_wind_leaves_the_cold_and_no_choice() {
    let mut stand = Stand::new("gap");
    let cutoff = hour(EVENING);
    let weather = Weather {
        gust_h: 1,
        water_mm: 0.0,
        ..CHANGING
    };
    stand.put(cutoff, &weather);
    stand.fix(cutoff, 60);
    let shares = |event| stand.shares(cutoff, "raw", event);
    for event in [
        "wind",
        "wind_or_cold",
        "wind_and_cold",
        "wind_and_cold_in_a_block",
    ] {
        assert!(shares(event).values().all(Option::is_none), "{event}");
    }
    assert_eq!(shares("cold")[&(1, 12, 24)], Some(11));
    let forecasts = stand.forecasts(cutoff);
    let wind = forecasts
        .iter()
        .find(|one| one.target.event.starts_with("wind/"));
    let reason = wind.unwrap().share.clone().unwrap_err();
    assert!(
        reason.starts_with("204 values are absent, the first is Gust: OtherTiming("),
        "{reason}"
    );
    for policy in ["move_by_0.10", "least_up_to_0.20", "least_gust"] {
        assert_eq!(stand.chosen(cutoff, "raw", policy), Chosen::Missing);
    }
    assert_eq!(
        stand.chosen(cutoff, "raw", "least_cold"),
        Chosen::Date(date(cutoff, 2))
    );
}

/// J01: one nanosecond after the cutoff is too late, for a new field and for a revision.
#[test]
fn only_what_was_ready_at_the_cutoff_takes_part() {
    let mut stand = Stand::new("ready");
    let cutoff = hour(EVENING);
    let late: UtcInstant = "2026-12-29T12:00:00.000000001Z".parse().unwrap();
    stand.put_part(cutoff, &CHANGING, 0..50, &|_| true, at(cutoff, 0));
    stand.put_part(
        cutoff,
        &CHANGING,
        50..51,
        &|name| name != "10fg",
        at(cutoff, 0),
    );
    stand.put_part(cutoff, &CHANGING, 50..51, &|name| name == "10fg", late);
    let windy = Weather {
        gust: |_, _| 30.0,
        ..CHANGING
    };
    stand.put_part(cutoff, &windy, 0..50, &|name| name == "10fg", late);
    stand.fix(cutoff, 60);
    assert!(
        stand
            .shares(cutoff, "raw", "wind")
            .values()
            .all(Option::is_none)
    );
    assert_eq!(stand.shares(cutoff, "raw", "cold")[&(1, 12, 24)], Some(11));
}

#[test]
fn evening_without_its_run_is_planned_all_the_same() {
    let mut stand = Stand::new("no-run");
    let cutoff = hour(EVENING);
    // The run of the day before does not stand in for it.
    stand.put(days_after(cutoff, -1), &CHANGING);
    let Some((_, Ok(count))) = stand.evening(cutoff, 60) else {
        panic!("nothing was done");
    };
    assert_eq!((count.new, count.without_share), (207, 207));
    let reason = "no fields of the run of 2026-12-29T00:00:00Z";
    let forecasts = stand.forecasts(cutoff);
    let local = forecasts
        .iter()
        .filter(|one| one.target.area == "isoc/Adygene");
    assert!(
        local.clone().count() == 195 && local.clone().all(|one| one.share == Err(reason.into()))
    );
    assert_eq!(stand.chosen(cutoff, "t21", "move_by_0.10"), Chosen::Missing);
}

#[test]
fn second_evening_looks_at_the_same_dates() {
    let mut stand = Stand::new("review");
    let first = hour(EVENING);
    let second = days_after(first, 1);
    stand.put(first, &CHANGING);
    stand.fix(first, 60);
    // The third date has become as bad as nobody expected, the second is good now.
    let turned = Weather {
        gust: |member, lead| if lead == 51 && member < 40 { 20.0 } else { 5.0 },
        celsius: |_, _| 0.0,
        gust_h: 3,
        water_mm: 0.0,
    };
    stand.put(second, &turned);
    stand.fix(second, 60);
    let review = |way, policy| stand.choice(second, way, policy, Phase::Review);
    let found = review("raw", "move_by_0.10").unwrap();
    assert_eq!(found.chosen, Chosen::Date(date(first, 2)));
    assert_eq!(
        found.scores,
        [
            (date(first, 2), Some(0.0)),
            (date(first, 3), Some(40.0 / 51.0))
        ]
    );
    assert_eq!(found.plan, first);
    let parent = stand.choice(first, "raw", "move_by_0.10", Phase::First);
    assert_eq!(found.parent, parent.unwrap().digest().ok());
    assert_eq!(review("raw", "least_up_to_0.20"), None);

    // The first date is over by the third evening, and without a run nothing is compared.
    let third = days_after(first, 2);
    assert_eq!(
        stand.chosen(second, "raw", "move_by_0.10"),
        Chosen::Date(date(second, 1))
    );
    stand.fix(third, 60);
    assert_eq!(
        stand.choice(third, "raw", "move_by_0.10", Phase::Review),
        None
    );
}

#[test]
fn review_without_a_run_only_keeps_the_date() {
    let mut stand = Stand::new("no-review");
    let first = hour(EVENING);
    let second = days_after(first, 1);
    stand.put(first, &CHANGING);
    stand.fix(first, 60);
    stand.fix(second, 60);
    let review = stand.choice(second, "raw", "move_by_0.10", Phase::Review);
    assert_eq!(review.unwrap().chosen, Chosen::NotReviewed(date(first, 3)));
}

#[test]
fn missed_evenings_are_written_down() {
    let mut stand = Stand::new("missed");
    let first = hour(EVENING);
    // Nothing had begun before the first evening.
    let closed = stand.close(first.checked_add(-3).unwrap());
    let worker = stand.worker();
    assert_eq!(worker.catch_up(closed, || None).unwrap(), None);
    stand.put(first, &CHANGING);
    stand.fix(first, 60);

    // Two evenings later the server starts again at 15 UTC.
    let later = days_after(first, 2).checked_add(3).unwrap();
    let closed = stand.close(later);
    let found = worker.catch_up(closed, || Some(at(later, 5))).unwrap();
    let reason = "the server did not work at that hour".to_owned();
    assert_eq!(found, Some((days_after(first, 2), Err(reason.clone()))));
    assert_eq!(stand.basis(days_after(first, 2)), Err(reason));
    let between = stand.basis(days_after(first, 1)).unwrap_err();
    assert_eq!(between, "nothing was calculated until the next evening");
    assert!(stand.forecasts(days_after(first, 1)).is_empty());

    // The hour was closed, but the thread had no time for it.
    let third = days_after(first, 3);
    stand.put(third, &CHANGING);
    stand.close(third);
    let late = third.checked_add(1).unwrap();
    let closed = stand.close(late);
    let Some((evening, Ok(_))) = worker.catch_up(closed, || Some(at(late, 5))).unwrap() else {
        panic!("nothing was done");
    };
    assert_eq!(evening, third);
    let entries = stand.entries(third);
    assert!(entries.len() > 200 && entries.iter().all(|one| !one.is_in_time()));
}

#[test]
fn full_quota_stops_only_the_calculation() {
    let mut stand = Stand::new("quota");
    let cutoff = hour(EVENING);
    stand.put(cutoff, &CHANGING);
    let mut worker = stand.worker();
    worker.quota_bytes = 1 << 10;
    let closed = stand.close(cutoff);
    let found = worker.catch_up(closed, || Some(at(cutoff, 60))).unwrap();
    let reason = "the quota of the experiment is used up".to_owned();
    assert_eq!(found, Some((cutoff, Err(reason.clone()))));
    assert_eq!(stand.basis(cutoff), Err(reason));
    assert_eq!(stand.entries(cutoff).len(), 1);
}

/// The first results stay with their times, whatever a later attempt has.
#[test]
fn interrupted_evening_goes_on_where_it_was() {
    let mut stand = Stand::new("interrupted");
    let cutoff = hour(EVENING);
    stand.put(cutoff, &CHANGING);
    let closed = stand.close(cutoff);
    // The inputs and the first candidate are fixed, then the clock is lost.
    let asked = Cell::new(0);
    let failing = || {
        asked.set(asked.get() + 1);
        (asked.get() <= 2).then(|| at(cutoff, 60))
    };
    assert!(stand.worker().catch_up(closed, failing).is_err());
    let before = stand.entries(cutoff);
    assert!(before.iter().all(|one| one.frozen_at == at(cutoff, 60)));
    assert!(
        !before
            .iter()
            .any(|one| matches!(one.entry, OutingEntry::Evening(_)))
    );

    stand.fix(cutoff, 3600);
    let after = stand.entries(cutoff);
    assert_eq!(after[..before.len()], before);
    let late = &after[before.len()..];
    assert!(!late.is_empty() && late.iter().all(|one| one.frozen_at == at(cutoff, 3600)));
    assert_eq!(after.len(), 207 + 3 * 2 + 2 + 1);
}

/// J20: other contents under the same key change neither the first ones nor the rest.
#[test]
fn conflict_leaves_the_first_forecast_and_the_other_candidates() {
    let cutoff = hour(EVENING);
    let mut source = Stand::new("conflict-source");
    source.put(cutoff, &CHANGING);
    source.fix(cutoff, 60);
    let mut other = source.entries(cutoff).swap_remove(0).entry;
    let OutingEntry::Forecast(one) = &mut other else {
        panic!("not a forecast");
    };
    one.share = Ok(0.75);

    let mut stand = Stand::new("conflict");
    stand.put(cutoff, &CHANGING);
    let mut log = OutingLog::open(&stand.config.node.root.join(DIRECTORY)).unwrap();
    log.freeze(std::slice::from_ref(&other), || Some(at(cutoff, 30)))
        .unwrap();
    let count = stand.fix(cutoff, 60);
    assert_eq!(count.new, 2 * 65 + 12);
    let entries = stand.entries(cutoff);
    assert_eq!(
        (&entries[0].entry, entries[0].frozen_at),
        (&other, at(cutoff, 30))
    );
    assert!(stand.shares(cutoff, "raw", "cold").is_empty());
    assert_eq!(stand.shares(cutoff, "t21", "cold")[&(1, 12, 24)], Some(11));
    assert!(stand.basis(cutoff).is_ok());
}

/// The history of Adygene shifts only its own candidates, and only out of evenings that
/// were fixed in time.
#[test]
fn three_weeks_of_errors_shift_the_temperature() {
    let mut stand = Stand::new("history");
    let cutoff = hour(EVENING);
    let calm = Weather {
        gust: |_, _| 5.0,
        celsius: |_, _| -4.0,
        gust_h: 3,
        water_mm: 0.0,
    };
    let first = days_after(cutoff, -9);
    for days in 0..=9 {
        let evening = days_after(first, days);
        let is_past = evening < cutoff;
        // Of the past only the temperature is needed.
        let is_wanted = |name: &str| !is_past || name == "2t";
        stand.put_part(evening, &calm, 0..MEMBERS, &is_wanted, at(evening, -HOUR_S));
    }
    stand.measure(first, 9 * 24, -12.0);
    for days in 0..9 {
        stand.fix(days_after(first, days), 60);
    }
    stand.fix(cutoff, 60);
    let cold = |way, days| {
        let start = 12 + (i64::from(days) - 1) * 24;
        stand.shares(cutoff, way, "cold")[&(days, start, start + 12)]
    };
    // Eight evenings for the first day, seven for the second.
    assert_eq!(
        [cold("raw", 1), cold("t21", 1), cold("half21", 1)].map(Option::unwrap),
        [0, 51, 0]
    );
    assert_eq!(cold("t21", 2), Some(0));
    let history = |days| {
        let mut forecasts = stand.forecasts(cutoff).into_iter();
        let found = forecasts
            .find(|one| one.target.candidate == "ifs_ens025/t21" && one.days == days)
            .unwrap();
        found.history
    };
    let first_day = history(1);
    assert_eq!(first_day.len(), 5);
    // Measured was 0.01 more at the odd hours.
    for ((dates, median), expected) in first_day.into_iter().zip([-8.0, -7.99, -8.0, -7.99, -8.0]) {
        assert_eq!(dates, 8);
        assert!((median.unwrap() - expected).abs() < 1e-4);
    }
    assert_eq!(history(2), [(7, None); 5]);
}

impl Stand {
    /// The same temperature at Adygene every hour.
    fn measure(&self, from: UtcHour, hours: u32, celsius: f64) {
        let stream = STREAMS
            .iter()
            .find(|one| one.site.name == "Adygene" && one.quantity == Quantity::Temperature)
            .unwrap();
        let series = ala::domain::StationSeries {
            source: ISOC.parse().unwrap(),
            station: stream.site.name.to_owned(),
            channel: stream.channel.to_owned(),
            host: stream.host.to_owned(),
            device: String::new(),
            field: stream.field.to_owned(),
            unit: stream.quantity.sent_unit().to_owned(),
        };
        let mut stations = Stations::open(&self.config.node.root, self.config.node.mode).unwrap();
        for hour in from.range(hours).unwrap() {
            let sample = ala::domain::StationSample {
                observed_at: at(hour, 10),
                since: None,
                is_rounded: false,
                // A value that never moves is taken for a stuck instrument.
                value: Some(celsius + 0.01 * (hour.start().unix() / HOUR_S % 2) as f64),
                text: None,
                message: None,
                qc: Quality::Ok,
            };
            let window = (hour.start(), hour.start().checked_add(600).unwrap());
            let answer = StationAnswer {
                source: ISOC.parse().unwrap(),
                channel: stream.channel.to_owned(),
                fields: [stream.field.to_owned()].into(),
                window,
                settled_until: window.1,
                series: [(series.clone(), vec![sample])].into(),
                sha256: Sha256Digest::of(b"answer"),
                received_at: at(hour, 700),
            };
            let taken = stations.accept(Origin::Live, &answer, &Default::default(), || {
                Some(at(hour, 700))
            });
            assert_eq!(taken.unwrap().new, 1);
        }
    }
}

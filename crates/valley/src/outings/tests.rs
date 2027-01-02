use std::cell::Cell;
use std::collections::BTreeMap;

use ala::config::{load_valley, load_window_eval};
use ala::core::{EventLimits, MEMBERS};
use ala::domain::{
    Access, FieldKey, FieldRecord, HeightCorrection, Interval, Level, Origin, Quality, SourceUnit,
    Statistic, SurfaceNode,
};
use ala::ingest::isoc::{ISOC, Quantity, STREAMS};
use ala::ingest::{Excerpt, HUT, HUT_TEMPERATURE, HUT_TEMPERATURE_UNIT, IFS_GRID};
use ala::store::{Chosen, Ledger, OutingChoice, OutingForecast, Phase, StationAnswer, Stations};
use ala::wire::{Name, Page, Sample};

use super::*;

mod rain;

/// Those of the settings in the repository.
const USUAL: EventLimits = EventLimits {
    min_gust_ms: 15.0,
    max_cold_c: -20.0,
    min_water_mm: 1.0,
};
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

/// Ground of the model at the node. To the hut it is 1.612 degrees warmer.
const GROUND_M: f64 = 3618.0;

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
            -22.0
        } else {
            -15.0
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
    surface_m: Option<f64>,
    /// The ensemble is loaded with the wind of its members.
    has_wind: bool,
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
            surface_m: Some(GROUND_M),
            has_wind: false,
            config,
        }
    }

    fn worker(&self) -> Worker {
        let digest = Sha256Digest::of(b"settings");
        Worker::new(&self.config, (self.settings.clone(), digest)).unwrap()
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
            surface_m: self.surface_m,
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
                if self.has_wind {
                    for name in ["10u", "10v"] {
                        put(name, above, Timing::Instant(lead(hours)), unit, 20.0);
                    }
                }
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
        self.archive().close(cutoff).unwrap();
        let mut ledger = Ledger::new(mode);
        ledger.advance(cutoff.start().into()).unwrap();
        self.store.put_object(&self.config.project_bytes).unwrap();
        let snapshot = ledger.snapshot(cutoff, self.config.snapshot_context());
        (cutoff, self.store.save(&snapshot.unwrap()).unwrap())
    }

    fn archive(&self) -> Archive {
        let node = &self.config.node;
        Archive::open(&node.root, node.state_stream.clone()).unwrap()
    }

    fn limit(&mut self, limits: EventLimits) {
        let experiment = &mut self.settings.experiment;
        experiment.min_gust_ms = limits.min_gust_ms;
        experiment.max_cold_c = limits.max_cold_c;
        experiment.min_water_mm = limits.min_water_mm;
    }

    fn events(&self) -> String {
        events_of(self.settings.experiment.limits())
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
                && one.target.event == format!("{event}/{}", self.events())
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
/// Only the strongest gusts are read, so the shares are the same without the mean wind.
#[test]
fn wind_of_the_members_changes_no_share() {
    let cutoff = hour(EVENING);
    let forecasts = |name: &str, has_wind: bool| {
        let mut stand = Stand::new(name);
        stand.has_wind = has_wind;
        stand.put(cutoff, &CHANGING);
        stand.fix(cutoff, 60);
        let found = stand.forecasts(cutoff).into_iter();
        found
            .map(|one| (one.target.clone(), one.days, one.votes, one.share.clone()))
            .collect::<Vec<_>>()
    };
    let found = forecasts("wind-with", true);
    assert!(found.iter().any(|(_, _, votes, _)| *votes > Some(0)));
    assert_eq!(found, forecasts("wind-without", false));
}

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
        .filter(|one| one.target.candidate != REGION_NAME);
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

const MILD: Weather = Weather {
    gust: |_, _| 5.0,
    celsius: |_, _| -4.0,
    gust_h: 3,
    water_mm: 0.0,
};

impl Stand {
    /// Nine former evenings and this one. Of the past only the temperature is needed.
    fn put_history(&mut self, cutoff: UtcHour) -> UtcHour {
        let first = days_after(cutoff, -9);
        for days in 0..=9 {
            let evening = days_after(first, days);
            let is_wanted = |name: &str| evening == cutoff || name == "2t";
            let ready = at(evening, -HOUR_S);
            self.put_part(evening, &MILD, 0..MEMBERS, &is_wanted, ready);
        }
        first
    }

    fn history(&self, cutoff: UtcHour, way: &str, days: u32) -> Vec<(usize, Option<f64>)> {
        let mut forecasts = self.forecasts(cutoff).into_iter();
        let found = forecasts
            .find(|one| one.target.candidate == format!("ifs_ens025/{way}") && one.days == days);
        found.unwrap().history
    }

    /// Cold on the whole outing so many days after the evening.
    fn cold(&self, cutoff: UtcHour, way: &str, days: u32) -> Option<u8> {
        let start = 12 + (i64::from(days) - 1) * 24;
        self.shares(cutoff, way, "cold")[&(days, start, start + 12)]
    }
}

/// The history of the hut shifts only its own candidates, and only out of evenings that
/// were fixed in time. Adygene has another one, which would change nothing here.
#[test]
fn three_weeks_of_errors_shift_the_temperature() {
    let mut stand = Stand::new("history");
    let cutoff = hour(EVENING);
    let first = stand.put_history(cutoff);
    stand.measure(first, 9 * 24, -22.0);
    stand.measure_adygene(first, 9 * 24, -4.0);
    for days in 0..=9 {
        stand.fix(days_after(first, days), 60);
    }
    // Eight evenings for the first day, seven for the second.
    let ways = ["raw", "t21", "half21"];
    assert_eq!(
        ways.map(|way| stand.cold(cutoff, way, 1)),
        [0, 51, 0].map(Some)
    );
    assert_eq!(stand.cold(cutoff, "t21", 2), Some(0));
    let first_day = stand.history(cutoff, "t21", 1);
    assert_eq!(first_day.len(), 5);
    // The node gives -2.388 for the hut. Measured was 0.01 more at the odd hours.
    let medians = [-19.612, -19.602, -19.612, -19.602, -19.612];
    for ((dates, median), expected) in first_day.into_iter().zip(medians) {
        assert_eq!(dates, 8);
        assert!((median.unwrap() - expected).abs() < 1e-4);
    }
    assert_eq!(stand.history(cutoff, "t21", 2), [(7, None); 5]);
    assert_eq!(stand.history(cutoff, "raw", 1), []);
}

/// A thermometer of the hut that has told nothing is a short history, whatever is known of
/// Adygene.
#[test]
fn history_of_adygene_does_not_stand_for_that_of_the_hut() {
    let mut stand = Stand::new("borrowed");
    let cutoff = hour(EVENING);
    let first = stand.put_history(cutoff);
    stand.measure_adygene(first, 9 * 24, -30.0);
    for days in 0..=9 {
        stand.fix(days_after(first, days), 60);
    }
    for way in ["t21", "half21"] {
        assert_eq!(stand.history(cutoff, way, 1), [(0, None); 5]);
        assert_eq!(stand.cold(cutoff, way, 1), Some(0));
    }
}

/// The limit is that of the temperature at the height of the hut, not of the model.
#[test]
fn cold_is_looked_for_at_the_height_of_the_hut() {
    let cutoff = hour(EVENING);
    let cold = |name: &str, surface_m, celsius| {
        let mut stand = Stand::new(name);
        stand.surface_m = Some(surface_m);
        stand.put(cutoff, &Weather { celsius, ..MILD });
        stand.fix(cutoff, 60);
        ["raw", "t21"].map(|way| stand.cold(cutoff, way, 1).unwrap())
    };
    // Below the limit at the node, but -19.988 at the hut, and then -20.088.
    assert_eq!(cold("above", GROUND_M, |_, _| -21.6), [0, 0]);
    assert_eq!(cold("below", GROUND_M, |_, _| -21.7), [51, 51]);
    // A node below the hut is the other way round.
    assert_eq!(cold("valley", 3170.0, |_, _| -19.0), [51, 51]);
    // Cold enough for the former experiment.
    assert_eq!(cold("warm", 3370.0, |_, _| -19.5), [0, 0]);
}

/// Each event says where it is looked at. Without the height of the model nothing is known
/// of the hut, and the wind stays.
#[test]
fn wind_does_not_need_the_height_of_the_hut() {
    let mut stand = Stand::new("places");
    let cutoff = hour(EVENING);
    stand.surface_m = None;
    stand.put(cutoff, &CHANGING);
    stand.fix(cutoff, 60);
    for way in ["raw", "t21", "half21"] {
        assert_eq!(stand.shares(cutoff, way, "wind")[&(1, 12, 24)], Some(10));
    }
    for one in stand.forecasts(cutoff) {
        let event = one.target.event.split('/').next().unwrap();
        let (area, is_known) = match event {
            _ if one.target.candidate == REGION_NAME => continue,
            "wind" => ("isoc/Adygene", true),
            "cold" => ("hut", false),
            _ => ("isoc/Adygene+hut", false),
        };
        assert_eq!(one.target.area, area, "{event}");
        assert_eq!(one.share.is_ok(), is_known, "{event}");
        if let Err(reason) = one.share {
            assert_eq!(reason, "the height of the model is not known");
        }
    }
}

/// The names stay in the log, so they must not change either.
#[test]
fn name_of_the_events_tells_their_limits_apart() {
    let name = |min_gust_ms, max_cold_c, min_water_mm| {
        events_of(EventLimits {
            min_gust_ms,
            max_cold_c,
            min_water_mm,
        })
    };
    assert_eq!(name(15.0, -20.0, 1.0), "w15-c20-hut-1");
    assert_eq!(name(12.5, -7.25, 0.1), "w12.5-c7.25-hut-0.1");
    let names = [
        name(15.0, 20.0, 1.0),
        name(15.0, -2.0, 0.1),
        name(15.0, (-20.0_f64).next_up(), 1.0),
        name(15.0_f64.next_up(), -20.0, 1.0),
        name(15.0, -20.0, 10.0),
    ];
    assert_eq!(names[0], "w15-c+20-hut-1");
    let different: BTreeSet<_> = names.iter().collect();
    assert_eq!(different.len(), names.len());
    assert!(!different.contains(&name(15.0, -20.0, 1.0)));
    // There is only one zero.
    assert_eq!(name(15.0, -0.0, 1.0), name(15.0, 0.0, 1.0));
    assert!(names.iter().all(|one| !one.contains('/')));
}

const LOWER: EventLimits = EventLimits {
    min_gust_ms: 12.5,
    max_cold_c: -12.0,
    min_water_mm: 1.0,
};

/// Gusts and temperatures between the two sets of limits, and no better day.
const BETWEEN: Weather = Weather {
    gust: |member, lead| {
        if lead % 24 == 3 && member < 10 {
            13.0
        } else {
            5.0
        }
    },
    celsius: |member, lead| {
        if lead % 24 == 12 && member >= 40 {
            -15.0
        } else {
            -5.0
        }
    },
    gust_h: 3,
    water_mm: 0.0,
};

#[test]
fn other_limits_give_other_shares_under_another_name() {
    let cutoff = hour(EVENING);
    let mut stand = Stand::new("limits");
    stand.put(cutoff, &BETWEEN);
    stand.limit(LOWER);
    assert_eq!(stand.events(), "w12.5-c12-hut-1");
    stand.fix(cutoff, 60);
    let share = |stand: &Stand, event| stand.shares(cutoff, "raw", event)[&(1, 12, 24)];
    let events = ["wind", "cold", "wind_or_cold"];
    assert_eq!(
        events.map(|event| share(&stand, event)),
        [10, 11, 21].map(Some)
    );
    let mut usual = Stand::new("limits-usual");
    usual.put(cutoff, &BETWEEN);
    usual.fix(cutoff, 60);
    assert_eq!(events.map(|event| share(&usual, event)), [0; 3].map(Some));
}

/// A change of the limits between two evenings, and in the middle of one.
#[test]
fn series_with_other_limits_share_the_log_and_nothing_else() {
    let first = hour(EVENING);
    let second = days_after(first, 1);
    let mut stand = Stand::new("series");
    for evening in [first, second] {
        stand.put(evening, &CHANGING);
    }
    stand.fix(first, 60);
    let kept = stand.entries(first);
    let chosen = stand.chosen(first, "raw", "move_by_0.10");
    assert_eq!(
        chosen,
        Chosen::Date(date(first, 3)),
        "there is something to review"
    );

    // The first candidate of the second evening is fixed, then the server stops and starts
    // again with other settings.
    let closed = stand.close(second);
    let asked = Cell::new(0);
    let failing = || {
        asked.set(asked.get() + 1);
        (asked.get() <= 2).then(|| at(second, 60))
    };
    assert!(stand.worker().catch_up(closed, failing).is_err());
    let begun = stand.entries(second);
    assert!(!begun.is_empty());
    stand.limit(LOWER);
    let count = stand.fix(second, 120);
    assert_eq!((count.new, count.without_share), (207, 12));

    assert_eq!(stand.entries(first), kept);
    let entries = stand.entries(second);
    assert_eq!(entries[..begun.len()], begun);
    let (ours, others) = (trial_of(LOWER), trial_of(USUAL));
    assert_ne!(ours, others);
    for one in &entries[begun.len()..] {
        let (trial, event) = match &one.entry {
            OutingEntry::Forecast(one) => (&one.target.trial, one.target.event.as_str()),
            OutingEntry::Choice(one) => {
                assert_eq!((one.phase, one.parent), (Phase::First, None));
                (&one.trial, "/w12.5-c12-hut-1")
            }
            OutingEntry::Evening(one) => (&one.trial, "/w12.5-c12-hut-1"),
        };
        assert_eq!(*trial, ours);
        assert!(event.ends_with("/w12.5-c12-hut-1"), "{event}");
    }
}

/// An entry as the former experiment wrote it: cold from -10 °C on, at Adygene.
fn former(entry: &OutingEntry) -> OutingEntry {
    let text = serde_json::to_string(entry).unwrap();
    let text = text
        .replace(&trial_of(USUAL), "window-live-v1/operational/window-w1")
        .replace("w15-c20-hut-1", "w15-c10-1")
        .replace("isoc/Adygene+hut", "isoc/Adygene")
        .replace("\"hut\"", "\"isoc/Adygene\"");
    serde_json::from_str(&text).unwrap()
}

/// The evenings of the former experiment stay as they were, and nothing of the new one
/// goes on from them.
#[test]
fn former_experiment_is_neither_changed_nor_continued() {
    let first = hour(EVENING);
    let mut source = Stand::new("former-source");
    source.put(first, &CHANGING);
    source.fix(first, 60);
    let entries: Vec<_> = source
        .entries(first)
        .iter()
        .map(|one| former(&one.entry))
        .collect();

    let mut stand = Stand::new("former");
    stand.put(first, &CHANGING);
    let mut log = OutingLog::open(&stand.config.node.root.join(DIRECTORY)).unwrap();
    log.freeze(&entries, || Some(at(first, 60))).unwrap();
    // The new settings begin with the next evening.
    assert_eq!(stand.evening(first, 90), None);
    // A day later the former experiment would have been looked at once more. The day that
    // nobody has calculated is not a gap of the new one, it had not begun.
    let third = days_after(first, 2);
    for evening in [days_after(first, 1), third] {
        stand.put(evening, &CHANGING);
    }
    stand.close(days_after(first, 1));
    stand.fix(third, 60);
    assert_eq!(stand.entries(days_after(first, 1)), []);

    let mut next = Stand::new("former-next");
    next.put(days_after(first, 1), &CHANGING);
    let mut log = OutingLog::open(&next.config.node.root.join(DIRECTORY)).unwrap();
    log.freeze(&entries, || Some(at(first, 60))).unwrap();
    next.fix(days_after(first, 1), 60);
    let review = next.choice(days_after(first, 1), "raw", "move_by_0.10", Phase::Review);
    assert_eq!(review, None);

    for stand in [&stand, &next] {
        let kept = stand.entries(first);
        assert!(kept.iter().map(|one| &one.entry).eq(&entries));
        assert!(kept.iter().all(|one| one.frozen_at == at(first, 60)));
    }
}

impl Stand {
    /// The same temperature at the hut every hour.
    fn measure(&self, from: UtcHour, hours: u32, celsius: f64) {
        let name = |text: &str| -> Name { text.parse().unwrap() };
        let mut archive = self.archive();
        for (id, hour) in (1..).zip(from.range(hours).unwrap()) {
            let sample = Sample {
                id,
                source: name(HUT),
                key: name(HUT_TEMPERATURE),
                unit: name(HUT_TEMPERATURE_UNIT),
                observed_at: at(hour, 10),
                received_at: at(hour, 10),
                value: Some(celsius + odd_hour(hour)),
                qc: Quality::Ok,
            };
            let page = Page {
                epoch: name("a"),
                oldest: 1,
                next_after: id,
                samples: vec![sample],
                frames: Vec::new(),
            };
            let ready = at(hour, 700);
            archive.accept(&page, ready, || Some(ready)).unwrap();
        }
    }

    /// The same at Adygene.
    fn measure_adygene(&self, from: UtcHour, hours: u32, celsius: f64) {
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
                value: Some(celsius + odd_hour(hour)),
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

/// A value that never moves is taken for a stuck instrument.
fn odd_hour(hour: UtcHour) -> f64 {
    0.01 * (hour.start().unix() / HOUR_S % 2) as f64
}

/// Everything that the log tells an evening by: another word here begins another trial and
/// leaves the kept evenings without their facts. The digest is older than the time zone of the
/// settings.
#[test]
fn plan_of_an_evening_never_changes() {
    let stand = Stand::new("plan");
    let nothing = "nothing".to_owned();
    let plan = Plan {
        cutoff: hour(EVENING),
        local: stand.config.project.utc_offset().unwrap(),
        settings: &stand.settings.experiment,
        inputs: Err(&nothing),
        past: &[],
        before: &[],
    };
    let entries = serde_json::to_string(&plan.candidates()).unwrap();
    for name in [
        "\"isoc/Adygene+hut+wis2/0-417-0-38486\"",
        "\"isoc/Adygene+hut\"",
        "\"2026-12-30T00:00:00Z\"",
    ] {
        assert!(entries.contains(name), "{name}");
    }
    assert_eq!(
        Sha256Digest::of(entries.as_bytes()).to_string(),
        "f4b8d7976c400b915c2d4f1a012255080dd91ccd20e174d443bb1a33d6af89bb"
    );
}

/// The evening stays at 12:00 UTC, only the outings move to six by the other clock.
#[test]
fn outings_start_by_the_clock_of_the_settings() {
    let mut stand = Stand::new("zone");
    let evening = hour(EVENING);
    stand.config.project.timezone = "Asia/Tokyo".to_owned();
    stand.fix(evening, 60);
    let starts: BTreeSet<_> = (stand.forecasts(evening).iter())
        .map(|one| (one.days, one.target.window.start().to_string()))
        .collect();
    let starts: Vec<_> = starts
        .iter()
        .map(|(days, start)| (*days, start.as_str()))
        .collect();
    assert_eq!(
        starts,
        [
            (1, "2026-12-29T21:00:00Z"),
            (2, "2026-12-30T21:00:00Z"),
            (3, "2026-12-31T21:00:00Z"),
        ]
    );
}

#[test]
fn zone_that_the_outings_do_not_fit_is_refused() {
    let mut stand = Stand::new("other-zone");
    let usual = stand.settings.experiment.clone();
    let fits = |minutes| check_zone(&usual, UtcOffset::from_minutes(minutes)).is_ok();
    let found = (-12 * 60..=14 * 60).step_by(15).filter(|one| fits(*one));
    assert_eq!(found.collect::<Vec<_>>(), [360, 540]);
    stand.config.project.timezone = "Asia/Kathmandu".to_owned();
    let settings = (stand.settings.clone(), Sha256Digest::of(b"settings"));
    let error = Worker::new(&stand.config, settings).err().unwrap();
    assert!(
        error.to_string().contains("do not fit the time zone"),
        "{error}"
    );
}

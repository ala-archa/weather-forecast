use std::path::PathBuf;

use serde_json::Value;

use ala::config::{load_valley, load_window_eval};
use ala::domain::{Origin, Quality, StationSample, StationSeries};
use ala::ingest::isoc::{ADYGENE, ISOC, Quantity, STREAMS};
use ala::ingest::{HUT, HUT_TEMPERATURE, HUT_TEMPERATURE_UNIT};
use ala::store::{Chosen, Evening as LastEntry, Event, StationAnswer};
use ala::wire::{Name, Page, Sample};

use super::*;

/// Evening of the first forecasts, numbered 0. The outing of the number 1 is on the next
/// day, the first of December.
const FIRST: &str = "2026-11-30T12:00:00Z";
const HOUR_S: i64 = 3600;
const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);
const RAW: &str = "ifs_ens025/raw";
const T21: &str = "ifs_ens025/t21";
const EITHER: &str = "wind_or_cold";

fn evening(number: i64) -> UtcHour {
    let first: UtcHour = FIRST.parse().unwrap();
    first.checked_add(number * 24).unwrap()
}

/// Six in the morning at the hut.
fn outing(number: i64) -> UtcHour {
    evening(number).checked_add(-12).unwrap()
}

fn after(time: UtcHour, seconds: i64) -> UtcInstant {
    time.start().checked_add(seconds).unwrap().into()
}

/// What a forecast says: the method, the event, the number of the outing and its hours.
type Told<'a> = &'a dyn Fn(&str, &str, i64, Slot) -> Option<f64>;

struct Stand {
    config: Loaded<ValleySettings>,
    settings: (WindowEval, Sha256Digest),
    log: OutingLog,
    events: EventLog,
    stations: Stations,
    archive: Archive,
    samples: u64,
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
        let root = format!("valley-outing-report-{}-{name}", std::process::id());
        let root = std::env::temp_dir().join(root);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        config.node.root.clone_from(&root);
        Self {
            log: OutingLog::open(&root.join(DIRECTORY)).unwrap(),
            events: EventLog::open(&root).unwrap(),
            stations: Stations::open(&root, config.node.mode).unwrap(),
            archive: Archive::open(&root, config.node.state_stream.clone()).unwrap(),
            samples: 0,
            settings: load_window_eval(&dir.join("weather-forecast-window-eval.yaml")).unwrap(),
            config,
        }
    }

    fn freeze(&mut self, entries: &[OutingEntry], time: UtcInstant) {
        self.log.freeze(entries, || Some(time)).unwrap();
    }

    fn close(&mut self, number: i64, settings: Sha256Digest, seconds: i64) {
        let cutoff = evening(number);
        let basis = Basis {
            snapshot: Sha256Digest::of(b"snapshot"),
            settings,
            program: "test".to_owned(),
            mode: self.config.node.mode.to_string(),
            run: outing(number).start(),
        };
        self.leave(number, Ok(basis), after(cutoff, seconds));
    }

    fn leave(&mut self, number: i64, basis: Result<Basis, String>, time: UtcInstant) {
        let last = LastEntry {
            trial: trial_of(self.settings.0.experiment.limits()),
            cutoff: evening(number),
            basis,
        };
        self.freeze(&[OutingEntry::Evening(last)], time);
    }

    /// Everything that is planned for the evening, with the shares and the choices, and
    /// the release of the map a minute later.
    fn work(&mut self, number: i64, told: Told<'_>, choose: &dyn Fn(&mut OutingChoice)) {
        self.forecast(number, told, choose, 60);
        self.close(number, self.settings.1, 60);
        self.release(number);
    }

    fn forecast(
        &mut self,
        number: i64,
        told: Told<'_>,
        choose: &dyn Fn(&mut OutingChoice),
        seconds: i64,
    ) {
        let cutoff = evening(number);
        let mut entries = plan((cutoff, BISHKEK), &self.settings.0);
        for entry in &mut entries {
            match entry {
                OutingEntry::Forecast(one) if one.target.candidate != REGION => {
                    let slot = Slot::of(one, BISHKEK);
                    let date = number + i64::from(one.days);
                    let method = one.target.candidate.as_str();
                    let share = told(method, event_name(&one.target), date, slot);
                    one.share = share.ok_or_else(|| "nothing".to_owned());
                    if method == T21 {
                        one.history = vec![(8, Some(1.0)), (7, None), (7, None)];
                    }
                }
                OutingEntry::Choice(one) => choose(one),
                _ => {}
            }
        }
        self.freeze(&entries, after(cutoff, seconds));
    }

    fn release(&mut self, number: i64) {
        let cutoff = evening(number);
        let event = Event::Released {
            stream: self.config.node.stream.clone(),
            seq: u64::try_from(number + 1).unwrap().try_into().unwrap(),
            manifest: Sha256Digest::of(b"manifest"),
            cutoff: Some(cutoff),
        };
        self.note(event, after(cutoff, 420));
    }

    fn note(&mut self, event: Event, time: UtcInstant) {
        self.events.register(&[(event, time)], time).unwrap();
    }

    /// Eighteen hours of an outing: a strong gust in the hours with these numbers, cold of
    /// the hut at these ones, and no messages of the wind in the lost hour.
    fn measure(&mut self, number: i64, windy: &[i64], cold: &[i64], lost: Option<i64>) {
        let start = outing(number);
        let sample = |time: UtcInstant, value: f64| StationSample {
            observed_at: time,
            since: None,
            is_rounded: false,
            value: Some(value),
            text: None,
            message: None,
            qc: Quality::Ok,
        };
        // A value that never moves is taken for a stuck instrument, and a jump of ten degrees
        // for an error. The warm hours would have been cold for the former experiment.
        let change = |hour: i64| 0.01 * (hour % 2) as f64;
        for hour in 0..=18 {
            let celsius = if cold.contains(&hour) { -21.5 } else { -12.0 };
            self.measure_hut(after(start, hour * HOUR_S + 10), celsius + change(hour));
        }
        // Adygene is always as warm as the hut never is, nobody asks it about the cold.
        let warm = (0..=18).map(|hour| sample(after(start, hour * HOUR_S + 10), change(hour)));
        let wind = |gust: f64, calm: f64| {
            let hours = (0..18).filter(move |hour| Some(*hour) != lost);
            hours
                .flat_map(|hour| (0..6).map(move |part| (hour, part)))
                .map(|(hour, part)| {
                    let is_strong = windy.contains(&hour) && part == 3;
                    let time = after(start, hour * HOUR_S + 300 + part * 600);
                    sample(time, if is_strong { gust } else { calm })
                })
                .collect::<Vec<_>>()
        };
        for (quantity, samples) in [
            (Quantity::Temperature, warm.collect()),
            (Quantity::Gust, wind(16.0, 5.0)),
            (Quantity::WindSpeed, wind(8.0, 3.0)),
            (Quantity::WindFrom, wind(200.0, 200.0)),
        ] {
            let stream = STREAMS
                .iter()
                .find(|one| one.site == ADYGENE && one.quantity == quantity)
                .unwrap();
            let series = StationSeries {
                source: ISOC.parse().unwrap(),
                station: stream.site.name.to_owned(),
                channel: stream.channel.to_owned(),
                host: stream.host.to_owned(),
                device: String::new(),
                field: stream.field.to_owned(),
                unit: quantity.sent_unit().to_owned(),
            };
            let end = start.checked_add(19).unwrap();
            let answer = StationAnswer {
                source: ISOC.parse().unwrap(),
                channel: stream.channel.to_owned(),
                fields: [stream.field.to_owned()].into(),
                window: (start.start(), end.start()),
                settled_until: end.start(),
                series: [(series, samples)].into(),
                sha256: Sha256Digest::of(b"answer"),
                received_at: after(end, 60),
            };
            let now = || Some(after(end, 60));
            let taken = self
                .stations
                .accept(Origin::Live, &answer, &Default::default(), now);
            assert!(taken.unwrap().new > 0);
        }
    }

    fn measure_hut(&mut self, time: UtcInstant, celsius: f64) {
        self.samples += 1;
        let name = |text: &str| -> Name { text.parse().unwrap() };
        let page = Page {
            epoch: name("a"),
            oldest: 1,
            next_after: self.samples,
            samples: vec![Sample {
                id: self.samples,
                source: name(HUT),
                key: name(HUT_TEMPERATURE),
                unit: name(HUT_TEMPERATURE_UNIT),
                observed_at: time,
                received_at: time,
                value: Some(celsius),
                qc: Quality::Ok,
            }],
            frames: Vec::new(),
        };
        let ready = time.shifted(60).unwrap();
        self.archive.accept(&page, ready, || Some(ready)).unwrap();
    }

    fn report(&self, [from, to]: [i64; 2], as_of: UtcHour, name: &str) -> Report {
        self.close_hour(as_of);
        let dir = self.config.node.root.join(name);
        self.ask([evening(from), evening(to), as_of], &dir).unwrap();
        Report(dir)
    }

    fn close_hour(&self, hour: UtcHour) {
        self.stations.close(hour).unwrap();
        self.archive.close(hour).unwrap();
    }

    fn ask(&self, times: [UtcHour; 3], dir: &Path) -> Result<Vec<String>, Box<dyn Error>> {
        let times = times.map(|time| time.to_string());
        let times = times.each_ref().map(OsStr::new);
        run(&self.config, &self.settings, times, dir)
    }
}

struct Report(PathBuf);

impl Report {
    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn manifest(&self) -> Value {
        serde_json::from_str(&self.text("manifest.json")).unwrap()
    }

    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        contents(&self.0)
    }

    /// The asked columns of the rows that have the given cells.
    fn rows(&self, name: &str, cells: &[(&str, &str)], columns: &[&str]) -> Vec<Vec<String>> {
        let text = self.text(name);
        let mut lines = text.lines().map(|line| line.split(',').collect::<Vec<_>>());
        let head = lines.next().unwrap();
        let place = |column: &str| {
            let place = head.iter().position(|one| *one == column);
            place.unwrap_or_else(|| panic!("{name} has no {column}"))
        };
        lines
            .filter(|line| {
                assert_eq!(line.len(), head.len(), "{name}: {line:?}");
                let mut cells = cells.iter();
                cells.all(|(column, cell)| line[place(column)] == *cell)
            })
            .map(|line| {
                let cells = columns.iter().map(|column| line[place(column)].to_owned());
                cells.collect()
            })
            .collect()
    }

    /// The only row of the main outings.
    fn main_row(&self, name: &str, cells: &[(&str, &str)], columns: &str) -> String {
        let slot = [
            ("days", "1"),
            ("outing_h", "12"),
            ("from_h", "6"),
            ("to_h", "18"),
        ];
        let cells: Vec<_> = slot.iter().chain(cells).copied().collect();
        self.row(name, &cells, columns)
    }

    fn row(&self, name: &str, cells: &[(&str, &str)], columns: &str) -> String {
        let columns: Vec<_> = columns.split(' ').collect();
        let rows = self.rows(name, cells, &columns);
        assert_eq!(rows.len(), 1, "{name} {cells:?}");
        rows[0].join(" ")
    }
}

/// Of all files below a directory.
fn contents(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for one in fs::read_dir(dir).unwrap() {
        let path = one.unwrap().path();
        let name = PathBuf::from(path.file_name().unwrap());
        if path.is_dir() {
            let below = contents(&path).into_iter();
            found.extend(below.map(|(one, bytes)| (name.join(one), bytes)));
        } else {
            found.insert(name, fs::read(&path).unwrap());
        }
    }
    found
}

/// Main shares of wind or cold on the first day by the number of the outing.
fn first_day(method: &str, date: i64) -> Option<f64> {
    let [raw, t21] = match date {
        1 => [0.5, 0.1],
        2 => [0.4, 0.1],
        3 => return (method != T21).then_some(0.6),
        4 => [0.3, 0.1],
        5 => [0.1, 0.6],
        _ => [0.1, 0.1],
    };
    Some(if method == T21 { t21 } else { raw })
}

fn told(method: &str, event: &str, date: i64, slot: Slot) -> Option<f64> {
    match (event, date, slot.days) {
        _ if slot != MAIN.on(slot.days) => Some(0.1),
        (EITHER, _, 1) => first_day(method, date),
        // The signal of the cold is gone on the second evening and comes back.
        (EITHER, 3, _) => Some(0.5),
        ("cold", 3, 3) => Some(0.5),
        ("cold", 3, 1) => Some(0.4),
        // Nothing is left of this date for the corrected one.
        (EITHER, 7, 3) => (method != T21).then_some(0.1),
        _ => Some(0.1),
    }
}

/// Of the model as it is, for the rule with a margin only.
fn choose(one: &mut OutingChoice) {
    if one.candidate != RAW || one.policy != "move_by_0.10" {
        return;
    }
    let (scores, place) = match evening_number(one.cutoff) {
        0 => ([0.5, 0.1, 0.5], 1),
        1 => ([0.4, 0.5, 0.5], 0),
        2 => ([0.6, 0.1, 0.3], 1),
        4 => ([0.3, 0.1, 0.1], 1),
        _ => return,
    };
    for (one, score) in one.scores.iter_mut().zip(scores) {
        one.1 = Some(score);
    }
    one.chosen = Chosen::Date(one.scores[place].0);
}

fn evening_number(cutoff: UtcHour) -> i64 {
    cutoff.hours_since(evening(0)) / 24
}

/// Nine evenings, of them four have nothing to compare. Wind on the first date, cold on
/// the third and the fifth, and an hour without wind on the fourth and the fifth.
fn worked(name: &str) -> Stand {
    worked_over(name, None)
}

/// The same, but from that evening on the releases are those of another stream.
fn worked_over(name: &str, change: Option<i64>) -> Stand {
    let mut stand = Stand::new(name);
    for number in 0..5 {
        if Some(number) == change {
            stand.config.node.stream = "later-area".parse().unwrap();
            assert_ne!(stand.config.node.stream, stand.config.node.state_stream);
        }
        stand.work(number, &told, &choose);
        if number == 0 {
            let confirmed = Event::Confirmed {
                stream: stand.config.node.stream.clone(),
                seq: 1_u64.try_into().unwrap(),
                recipient: "edge.test".to_owned(),
            };
            stand.note(confirmed, after(evening(0), 35 * 60));
        }
        if number == 1 {
            let mut review = stand
                .log
                .read(evening(1))
                .unwrap()
                .into_iter()
                .find_map(|one| match one.entry {
                    OutingEntry::Choice(one) if one.candidate == RAW => Some(one),
                    _ => None,
                })
                .unwrap();
            review.plan = evening(0);
            review.phase = Phase::Review;
            for (one, score) in review.scores.iter_mut().zip([0.3, 0.1, 0.0]) {
                one.1 = Some(score);
            }
            review.scores.truncate(2);
            review.chosen = Chosen::Date(outing(3).start());
            stand.freeze(&[OutingEntry::Choice(review)], after(evening(1), 60));
        }
    }
    stand.leave(5, Err("the server slept".to_owned()), after(evening(6), 0));
    stand.forecast(6, &told, &choose, 60 * 9);
    stand.close(6, stand.settings.1, 60 * 9);
    stand.release(6);
    // Nothing at all of the seventh one, and no release after the eighth.
    stand.forecast(8, &told, &choose, 60);
    stand.close(8, stand.settings.1, 60);

    stand.measure(1, &[2], &[], None);
    stand.measure(2, &[], &[], None);
    stand.measure(3, &[], &[9], None);
    stand.measure(4, &[], &[], Some(5));
    stand.measure(5, &[], &[3], Some(5));
    for number in 6..=11 {
        stand.measure(number, &[], &[], None);
    }
    stand
}

fn all_over() -> UtcHour {
    evening(12)
}

const MAIN_EVENT: (&str, &str) = ("event", EITHER);

#[test]
fn j21_absent_forecasts_and_outcomes_are_counted_with_their_reasons() {
    let stand = worked("coverage");
    let report = stand.report([0, 8], all_over(), "report");
    let of = |candidate, event, side| {
        let cells = [
            ("candidate", candidate),
            ("event", event),
            ("side", side),
            ("days", "1"),
            ("outing_h", "12"),
            ("from_h", "6"),
            ("to_h", "18"),
        ];
        let rows = report
            .rows("coverage.csv", &cells, &["code", "n"])
            .into_iter();
        rows.map(|one| one.join(" ")).collect::<Vec<_>>()
    };
    let common = ["late 1", "left_out 1", "no_release 1"];
    assert_eq!(
        of(T21, EITHER, "forecast"),
        [&common[..], &["no_share 1", "not_ready 1", "ok 4"]].concat()
    );
    assert_eq!(
        of(RAW, EITHER, "forecast"),
        [&common[..], &["not_ready 1", "ok 5"]].concat()
    );
    let truth = ["full 7", "known_with_gaps 1", "unknown 1"];
    assert_eq!(of(RAW, EITHER, "truth"), truth);
    // The cold does not wait for the wind.
    assert_eq!(of(RAW, "cold", "truth"), ["full 9"]);
    // The region is planned and not a dry one.
    let region = report.rows(
        "forecasts.csv",
        &[("candidate", REGION)],
        &["share", "truth_3h"],
    );
    assert_eq!(region.len(), 9 * 12);
    assert!(region.iter().all(|row| row[..] == ["", "not_run"]));

    let states = report.rows("evenings.csv", &[], &["state", "release"]);
    let states: Vec<_> = states.iter().map(|row| row.join(" ")).collect();
    let mut expected = vec!["ok confirmed"];
    expected.extend(["ok unknown"; 4]);
    expected.extend(["left_out no_release", "ok unknown"]);
    expected.extend(["not_ready no_release", "ok no_release"]);
    assert_eq!(states, expected);
    // Each candidate has its own delay, the late evening is one of the seven.
    let delays = |candidate| {
        let cells = [("candidate", candidate)];
        report.row(
            "delays.csv",
            &cells,
            "evenings late least_s median_s most_s",
        )
    };
    assert_eq!(delays(T21), "7 1 60 60 540");
}

/// Both samples, both masks, and the same numbers out of the rows of the forecasts.
#[test]
fn j21_scores_can_be_counted_again_from_the_rows() {
    let stand = worked("scores");
    let report = stand.report([0, 8], all_over(), "report");
    let of = |mask, sample| {
        let cells = [
            ("method", T21),
            MAIN_EVENT,
            ("cold", "3h"),
            ("mask", mask),
            ("sample", sample),
        ];
        let columns = "n_dates n_truth n_pairs n_control_return n_short_history \
                       n_short_moments brier brier_control";
        report.main_row("scores.csv", &cells, columns)
    };
    // Full are 1 (bad), 2 and 3 (bad, without the correction): 0.81, 0.01 and 0.16
    // against 0.25, 0.16 and 0.16. With gaps 5 is known too: 0.16 against 0.81.
    assert_eq!(of("full", "service"), "9 8 3 1 2 4 0.32666667 0.19000000");
    assert_eq!(of("full", "paired"), "9 8 2 0 2 4 0.41000000 0.20500000");
    assert_eq!(of("known", "service"), "9 8 4 1 3 6 0.28500000 0.34500000");
    let signals = |side| {
        let cells = [
            ("method", T21),
            MAIN_EVENT,
            ("cold", "3h"),
            ("mask", "full"),
            ("sample", "service"),
            ("cut", "0.20"),
            ("side", side),
        ];
        let columns = "hits false_alarms misses quiet missed_share false_share found_at_quota";
        report.main_row("signals.csv", &cells, columns)
    };
    assert_eq!(signals("method"), "1 0 1 1 0.50000000 0.00000000 2");
    assert_eq!(signals("control"), "2 1 0 0 0.00000000 0.33333333 2");

    // The same for every event, slot and definition, without the code of the report.
    type Key = Vec<String>;
    let mut shares = BTreeMap::<(String, Key), BTreeMap<String, Vec<String>>>::new();
    let slot = ["event", "days", "outing_h", "from_h", "to_h"];
    let columns = [&["candidate", "window_start", "share", "code"][..], &slot].concat();
    for step in ["3h", "1h"] {
        let truth = [format!("truth_{step}"), format!("full_{step}")];
        let mut columns = columns.clone();
        columns.extend(truth.iter().map(String::as_str));
        for row in report.rows("forecasts.csv", &[], &columns) {
            let mut key = row[4..9].to_vec();
            key[0] = key[0].split('/').next().unwrap().to_owned();
            key.push(step.to_owned());
            let cells = [&row[2..3], &row[9..]].concat();
            let dates = shares.entry((row[0].clone(), key)).or_default();
            assert_eq!(cells[0].is_empty(), row[3] != "ok");
            assert!(dates.insert(row[1].clone(), cells).is_none());
        }
    }
    let mut compared = 0;
    let columns = [&["method", "brier", "brier_control"][..], &slot, &["cold"]].concat();
    let cells = [("mask", "full"), ("sample", "service")];
    for row in report.rows("scores.csv", &cells, &columns) {
        if row[0].ends_with("independent") {
            continue;
        }
        let own = &shares[&(row[0].clone(), row[3..].to_vec())];
        let control = &shares[&(RAW.to_owned(), row[3..].to_vec())];
        let mut errors = Vec::new();
        for (date, cells) in control {
            let [share, truth, is_full] = &cells[..] else {
                panic!("{cells:?}");
            };
            let (Ok(share), "true") = (share.parse::<f64>(), is_full.as_str()) else {
                continue;
            };
            let truth = if truth == "yes" { 1.0 } else { 0.0 };
            let candidate = own[date][0].parse().unwrap_or(share);
            errors.push([candidate, share].map(|share| (share - truth) * (share - truth)));
        }
        for (place, column) in [(0, 1), (1, 2)] {
            let mean = errors.iter().map(|one| one[place]).sum::<f64>() / errors.len() as f64;
            assert!(
                (mean - row[column].parse::<f64>().unwrap()).abs() < 1e-8,
                "{row:?}"
            );
        }
        compared += 1;
    }
    // Two candidates, five events, thirteen slots and two definitions.
    assert_eq!(compared, 2 * 5 * 13 * 2);
}

#[test]
fn j21_losses_have_their_bounds_and_dates() {
    let stand = worked("losses");
    let report = stand.report([0, 8], all_over(), "report");
    let cells = [
        ("method", T21),
        MAIN_EVENT,
        ("cold", "3h"),
        ("sample", "service"),
    ];
    let columns = "n_dates n_without_control n_full n_event_with_gaps n_unknown change_full \
                   change_event_with_gaps change_known lower upper withdrawn added";
    // The first date is lost, the fifth is won back on a day with gaps, and of the
    // fourth nobody knows. The names of the dates are those of Bishkek.
    assert_eq!(
        report.main_row("losses.csv", &cells, columns),
        "9 4 3 1 1 -1 1 0 -1 0 2026-12-01 2026-12-02 2026-12-04 2026-12-05"
    );
    // The cold of the third and of the fifth day, each between two warm ones.
    let cells = [
        ("method", T21),
        ("event", "cold"),
        ("cold", "3h"),
        ("sample", "service"),
    ];
    let columns = "n_compared n_incomplete n_uncovered missed_starts missed_starts_control \
                   worst_episodes worst_episodes_control";
    assert_eq!(
        report.main_row("episodes.csv", &cells, columns),
        "2 0 0 1 1 1 1"
    );

    let manifest = report.manifest();
    let verdict = &manifest["verdicts"][T21];
    assert_eq!(verdict["conclusion"], "not_enough_data");
    let told =
        |name: &str| -> Vec<String> { serde_json::from_value(verdict[name].clone()).unwrap() };
    let shortages = told("shortages");
    assert_eq!(
        shortages[0],
        "trial: the period was not registered before it began"
    );
    assert_eq!(shortages[1], "main: 3 independent days of 30");
    let violations = told("violations");
    let expected = "main: a loss on the days with gaps is not excluded".to_owned();
    assert!(violations.contains(&expected), "{violations:?}");
    assert_eq!(manifest["is_registered"], false);
    assert_eq!(manifest["not_run"].as_array().unwrap().len(), 3);
}

/// Shares that are always right, for longer than the conclusion needs. The report still
/// gives none: nobody has registered the period, and the command has no word for it.
#[test]
fn j21_command_never_concludes_in_favour_of_a_candidate() {
    let mut stand = Stand::new("perfect");
    let perfect = |method: &str, _: &str, date: i64, _: Slot| {
        let miss = if method == T21 { 0.0 } else { 0.3 };
        Some(if date % 2 == 1 { 1.0 - miss } else { miss })
    };
    let evenings = 64;
    for number in 0..evenings {
        stand.work(number, &perfect, &|_| {});
    }
    for number in 1..=evenings + 2 {
        let is_bad = number % 2 == 1;
        let hours: &[i64] = if is_bad { &[3, 6] } else { &[] };
        stand.measure(number, hours, hours, None);
    }
    let report = stand.report([0, evenings - 1], evening(evenings + 3), "report");
    let verdict = &report.manifest()["verdicts"][T21];
    assert_eq!(verdict["conclusion"], "not_enough_data");
    let registered = "trial: the period was not registered before it began";
    assert_eq!(verdict["shortages"], json!([registered]));
    assert_eq!(verdict["violations"], json!([]));
    // One that is the same as the control gains nothing either.
    let other = &report.manifest()["verdicts"]["ifs_ens025/half21"];
    assert_eq!(other["conclusion"], "not_enough_data");
    assert!(
        other["violations"][0]
            .as_str()
            .unwrap()
            .starts_with("main: the error")
    );
}

#[test]
fn j21_changes_choices_and_gaps_have_no_substitutes() {
    let stand = worked("choices");
    let report = stand.report([0, 8], all_over(), "report");
    let main = [("outing_h", "12"), ("from_h", "6"), ("to_h", "18")];
    // The cold of the third date is taken back on the second evening under a common
    // signal, it was cold, and the third evening tells it again.
    let start = outing(3).start().to_string();
    let cells = [
        &main[..],
        &[
            ("candidate", RAW),
            ("event", "cold"),
            ("part_start", &start),
        ],
    ];
    let columns = [
        "old_days",
        "new_days",
        "change",
        "hidden",
        "truth",
        "withdrawal",
    ];
    let rows = report.rows("transitions.csv", &cells.concat(), &columns);
    let rows: Vec<_> = rows.iter().map(|row| row.join(" ")).collect();
    assert_eq!(
        rows,
        [
            "3 2 cleared yes yes wrong",
            "3 1 held no yes no",
            "2 1 raised no yes no"
        ]
    );
    // Nothing stands for the corrected share that is absent.
    let cells = [
        &main[..],
        &[
            ("candidate", T21),
            ("event", EITHER),
            ("part_start", &start),
        ],
    ];
    let rows = report.rows(
        "transitions.csv",
        &cells.concat(),
        &["change", "new_absent"],
    );
    assert_eq!(
        rows,
        [["held", ""], ["unknown", "missing"], ["unknown", "missing"]]
    );
    let revisions = |event, days: [&str; 2], columns| {
        let more = [
            ("candidate", RAW),
            ("event", event),
            ("old_days", days[0]),
            ("new_days", days[1]),
        ];
        report.row("revisions.csv", &[&main[..], &more].concat(), columns)
    };
    // From the third to the second day seven dates are planned: those of the evenings
    // from 0 to 7 without the pairs with the seventh evening.
    let columns =
        "n_planned n_unknown raised held cleared quiet wrong hidden hidden_wrong returned";
    assert_eq!(revisions("cold", ["3", "2"], columns), "6 2 0 0 1 3 1 1 1 ");
    assert_eq!(
        revisions("cold", ["3", "1"], columns),
        "6 3 0 1 0 2 0 0 0 1"
    );

    let gap = |candidate, hidden, way| {
        let cells = [
            ("candidate", candidate),
            MAIN_EVENT,
            ("hidden_h", hidden),
            ("way", way),
        ];
        let columns = "n_dates n_lost n_compared brier brier_last hits misses";
        report.row("gaps.csv", &cells, columns)
    };
    // Dates 3 to 7, of them 3, 6 and 7 are full. The last two have no fresh forecast:
    // 0.16, 0.01 and 0.01. A day older the third one has 0.5 instead of 0.6.
    assert_eq!(gap(RAW, "0", "last"), "5 0 3 0.06000000 0.06000000 1 0");
    assert_eq!(gap(RAW, "24", "last"), "5 0 3 0.09000000 0.09000000 1 0");
    // Only the third one has a forecast right before the last.
    assert_eq!(gap(RAW, "0", "previous"), "5 0 2 0.13000000 0.08500000 1 0");
    // The corrected ones have nothing at all of the seventh date.
    assert_eq!(gap(T21, "0", "last"), "5 1 2 0.13000000 0.13000000 1 0");

    let policy = |columns| {
        let cells = [
            ("candidate", RAW),
            ("policy", "move_by_0.10"),
            ("evenings", "all"),
        ];
        report.row("policies.csv", &cells, columns)
    };
    // The first evening moves from the wind to a good day. The second one stays. The
    // third leaves the cold for an unknown day, the fifth a cold day with gaps.
    let columns = "n_planned n_missing n_full n_moved n_dates first_any chosen_any better worse";
    assert_eq!(policy(columns), "9 5 1 1 1 1 0 1 0");
    assert_eq!(policy("n_all saved_lower saved_upper"), "4 2 3");
    let columns = "n_planned n_waiting n_unavailable n_reviewed n_changed n_full bad_kept \
                   bad_lowest bad_reviewed";
    let cells = [("candidate", RAW)];
    assert_eq!(
        report.row("reviews.csv", &cells, columns),
        "3 0 2 1 1 1 0 1 1"
    );
}

#[test]
fn j21_hut_keeps_only_what_it_has_confirmed() {
    let stand = worked("hut");
    let report = stand.report([0, 2], all_over(), "report");
    let rows = report.rows(
        "hut.csv",
        &[],
        &[
            "without_connection_h",
            "release_seq",
            "state",
            "shows_the_whole_outing",
        ],
    );
    let rows: Vec<_> = rows.iter().map(|row| row.join(" ")).collect();
    // Confirmed eleven hours before the first outing, and nothing after that. What is
    // in a release that is not kept any more is not made up.
    let (nothing, gone) = ("empty false", "1 no_manifest ");
    let expected = [
        format!("0 {gone}"),
        format!("24  {nothing}"),
        format!("48  {nothing}"),
        format!("0 {gone}"),
        format!("24 {gone}"),
        format!("48  {nothing}"),
        format!("0 {gone}"),
        format!("24 {gone}"),
        format!("48 {gone}"),
    ];
    assert_eq!(rows, expected);
}

/// An evening has the release of the stream that was there then.
#[test]
fn j21_change_of_the_stream_loses_no_evening() {
    let stand = worked("one-stream");
    let usual = stand.report([0, 8], all_over(), "report").files();
    for change in [1, 3] {
        let stand = worked_over(&format!("streams-{change}"), Some(change));
        let mut found = stand.report([0, 8], all_over(), "report").files();
        assert_eq!(found.len(), usual.len());
        // It names the settings.
        found.remove(Path::new("manifest.json"));
        for (name, bytes) in found {
            assert!(bytes == usual[&name], "{}", name.display());
        }
    }
}

#[test]
fn j21_same_question_has_the_same_answer_and_changes_nothing() {
    let stand = worked("repeat");
    // As the server leaves it, without files of the open databases.
    let states = |stand: &Stand| {
        let mut files = contents(&stand.config.node.root);
        files.retain(|path, _| {
            let name = path.to_string_lossy();
            !name.starts_with("report") && !name.ends_with("-shm") && !name.ends_with("-wal")
        });
        files
    };
    stand.close_hour(all_over());
    let before = states(&stand);
    assert!(before.len() >= 3);
    let first = stand.report([0, 8], all_over(), "report-1");
    let second = stand.report([0, 8], all_over(), "report-2");
    // Without printing the whole files.
    assert!(first.files() == second.files());
    assert!(states(&stand) == before);

    // At an earlier time other outcomes are known, and that is another report.
    let earlier = stand.report([0, 1], evening(2), "report-3");
    let later = stand.report([0, 1], all_over(), "report-4");
    let name = |report: &Report| report.manifest()["run_id"].as_str().unwrap().to_owned();
    assert_ne!(name(&earlier), name(&later));
    let cells = [("candidate", RAW), ("event", "wind/w15-c20-hut-1")];
    let truths = |report: &Report| {
        let mut rows = report.rows("forecasts.csv", &cells, &["window_start", "truth_3h"]);
        rows.retain(|row| row[0] == outing(3).start().to_string());
        rows.dedup();
        rows.into_iter()
            .map(|row| row[1].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(truths(&earlier), ["not_over"]);
    assert_eq!(truths(&later), ["no"]);
    // It is neither a loss nor a gap: such a date does not take part yet. The second
    // outing has just ended, and its measurements are still on their way.
    let cells = [
        ("method", T21),
        MAIN_EVENT,
        ("cold", "3h"),
        ("sample", "service"),
    ];
    let columns = "n_dates n_unknown";
    assert_eq!(earlier.main_row("losses.csv", &cells, columns), "1 0");
}

#[test]
fn j21_unclear_questions_leave_nothing_behind() {
    let mut stand = Stand::new("refusals");
    let dir = stand.config.node.root.join("report");
    let refused = |stand: &Stand, times| {
        let error = stand.ask(times, &dir).unwrap_err().to_string();
        assert!(!dir.exists());
        error
    };
    let (first, last) = (evening(0), evening(1));
    let next = first.checked_add(1).unwrap();
    assert!(refused(&stand, [last, first, last]).contains("must follow"));
    assert!(refused(&stand, [next, last, last]).contains("at 12:00 UTC"));
    // An hour that is not closed may still get measurements.
    assert!(refused(&stand, [first, last, evening(5)]).contains("not closed"));

    stand.settings.0.experiment.alert_cut = 0.3;
    assert!(refused(&stand, [first, last, last]).contains("only for the limit of 0.2"));
    stand.settings.0.experiment.alert_cut = 0.2;
    stand.config.node.root.push("nowhere");
    let root = stand.config.node.root.clone();
    assert!(refused(&stand, [first, last, last]).contains("there is no such state"));
    assert!(!root.exists());
    // The server works, but this experiment was never on.
    for name in ["events", "observations", "stations"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    assert!(refused(&stand, [first, last, last]).contains("no outings yet"));
    assert!(!root.join(DIRECTORY).exists());
    stand.config.node.root.pop();
}

#[test]
fn j21_other_settings_are_another_experiment() {
    let mut stand = Stand::new("settings");
    stand.forecast(0, &told, &choose, 60);
    stand.close(0, Sha256Digest::of(b"other"), 60);
    stand.release(0);
    let report = stand.report([0, 0], evening(1), "report");
    let codes = report.rows("forecasts.csv", &[("candidate", T21)], &["code", "share"]);
    assert_eq!(codes.len(), 65);
    assert!(codes.iter().all(|row| row[..] == ["other_settings", ""]));
}

/// Wind in the afternoon, then cold in the morning before the wind, then cold only after
/// the planned end, then a good day with two signals.
#[test]
fn j21_factors_parts_and_late_returns_are_counted_apart() {
    let mut stand = Stand::new("parts");
    let told = |_: &str, event: &str, date: i64, slot: Slot| {
        let hours = (slot.outing_h, slot.from_h, slot.to_h);
        let of = |shares: [f64; 4]| shares[usize::try_from(date - 1).unwrap()];
        Some(match (event, slot.days, hours) {
            (EITHER, 1, (12, 6, 18)) => of([0.5, 0.6, 0.1, 0.1]),
            (EITHER, 1, (12, 12, 18)) => of([0.5, 0.5, 0.1, 0.3]),
            (EITHER, 1, (18, 6, 24)) => of([0.1, 0.1, 0.5, 0.1]),
            (EITHER, 2, (12, 6, 18)) => 0.3,
            (EITHER, 2, (18, 6, 24)) => 0.4,
            ("wind", 1, (12, 6, 18)) => of([0.5, 0.1, 0.1, 0.5]),
            ("cold", 1, (12, 6, 18)) => of([0.1, 0.1, 0.1, 0.5]),
            _ => 0.1,
        })
    };
    for number in 0..4 {
        stand.work(number, &told, &|_| {});
    }
    stand.measure(1, &[8], &[], None);
    stand.measure(2, &[9], &[3], None);
    stand.measure(3, &[], &[15], None);
    stand.measure(4, &[], &[], None);
    // Seen only by those who look every hour.
    stand.measure(5, &[], &[4], None);
    stand.measure(6, &[], &[], None);
    let report = stand.report([0, 3], evening(7), "report");

    let onsets = |hours: [&str; 3]| {
        let cells = [
            ("method", RAW),
            ("days", "1"),
            ("outing_h", hours[0]),
            ("from_h", hours[1]),
            ("to_h", hours[2]),
        ];
        let columns = "n_full n_quiet_before n_began n_new_factor hits false_alarms misses \
                       quiet first_part_right first_part_earlier first_part_later \
                       first_part_untold";
        report.row("onsets.csv", &cells, columns)
    };
    assert_eq!(onsets(["12", "12", "18"]), "4 3 1 1 1 1 0 1 1 0 1 0");
    assert_eq!(onsets(["18", "18", "24"]), "4 2 1 0 0 0 1 1 2 0 0 1");

    let factors = |way| {
        let cells = [("method", RAW), ("days", "1"), ("way", way)];
        let columns = "n_full right_alarms missed_some named_none named_exactly n_both hits \
                       false_alarms misses quiet";
        report.row("factors.csv", &cells, columns)
    };
    assert_eq!(factors("members"), "4 2 1 1 1 1 0 0 1 3");
    assert_eq!(factors("independent"), "4 2 1 1 1 1 0 1 1 2");
    assert_eq!(factors("two_signals"), "4 2 1 1 1 1 0 1 1 2");

    let returns = |told_by, margin| {
        let cells = [("method", RAW), ("told_by_h", told_by), ("margin", margin)];
        report.row("returns.csv", &cells, "n_full n_moved bad_first bad_chosen")
    };
    // The margin itself is not enough: 0.5 against 0.4.
    assert_eq!(returns("12", "0.00"), "4 2 3 3");
    assert_eq!(returns("12", "0.10"), "4 2 3 3");
    assert_eq!(returns("18", "0.00"), "4 1 3 2");
    assert_eq!(returns("18", "0.10"), "4 0 3 3");

    // Shares of the factors as if they were independent: 0.55, 0.19, 0.19 and 0.75.
    let cells = [
        ("method", "ifs_ens025/raw+independent"),
        MAIN_EVENT,
        ("cold", "3h"),
        ("mask", "full"),
        ("sample", "service"),
    ];
    let columns = "n_pairs brier brier_control";
    let found = report.main_row("scores.csv", &cells, columns);
    assert_eq!(found, "4 0.36430000 0.10750000");

    let truth = |event: &str, number| {
        let event = format!("{event}/w15-c20-hut-1");
        let start = outing(number).start().to_string();
        let cells = [
            ("candidate", RAW),
            ("event", event.as_str()),
            ("window_start", start.as_str()),
            ("outing_h", "12"),
            ("from_h", "6"),
            ("to_h", "18"),
        ];
        let mut rows = report.rows("forecasts.csv", &cells, &["truth_3h", "truth_1h"]);
        rows.dedup();
        assert_eq!(rows.len(), 1);
        rows[0].join(" ")
    };
    // Both have come, but not in the same three hours.
    assert_eq!(truth("wind_and_cold", 2), "yes yes");
    assert_eq!(truth("wind_and_cold_in_a_block", 2), "no no");
    assert_eq!(truth("cold", 5), "no yes");
}

/// The outcome of the cold is that of the thermometer of the hut, with the limit itself. It
/// is not replaced by that of Adygene where the hut has told nothing.
#[test]
fn cold_is_that_of_the_hut_from_twenty_degrees_on() {
    let mut stand = Stand::new("hut-facts");
    for number in 0..4 {
        stand.work(number, &told, &|_| {});
    }
    // The wind and the temperature of Adygene are always there, it is warm.
    for number in 1..=4 {
        stand.samples += 1;
        stand.measure(number, &[], &[], None);
    }
    let as_of = evening(5);
    let report = stand.report([0, 3], as_of, "usual");
    let facts = |report: &Report, number: i64| {
        let (start, end) = (outing(number), outing(number).checked_add(12).unwrap());
        let (start, end) = (start.start().to_string(), end.start().to_string());
        let cells = [("start", &*start), ("end", &*end)];
        let columns = ["place", "factor", "definition", "outcome", "usable"];
        let rows = report.rows("facts.csv", &cells, &columns).into_iter();
        rows.map(|row| row.join(" ")).collect::<Vec<_>>()
    };
    let expected = |three: &str, one: &str| {
        let wind = "isoc/Adygene wind 1h no 12".to_owned();
        vec![
            wind,
            format!("hut cold 3h {three}"),
            format!("hut cold 1h {one}"),
        ]
    };
    assert_eq!(facts(&report, 1), expected("no 5", "no 13"));
    let places = &report.manifest()["places"];
    assert_eq!(*places, json!({ "wind": "isoc/Adygene", "cold": "hut" }));
    assert_eq!(report.manifest()["max_cold_c"], -20.0);

    let mut stand = Stand::new("hut-limit");
    for number in 0..3 {
        stand.work(number, &told, &|_| {});
    }
    for (number, celsius) in [(1, -20.0), (2, -19.9)] {
        for hour in 0..=18 {
            let value = if hour == 6 {
                celsius
            } else {
                -15.0 - 0.01 * hour as f64
            };
            stand.measure_hut(after(outing(number), hour * HOUR_S + 10), value);
        }
    }
    let report = stand.report([0, 2], as_of, "limit");
    let of = |number, place: usize| facts(&report, number)[place].clone();
    assert_eq!(of(1, 1), "hut cold 3h yes 5");
    assert_eq!(of(2, 1), "hut cold 3h no 5");
    assert_eq!(of(3, 1), "hut cold 3h unknown 0");
}

/// The evening of the former experiment is in the period, but not in the numbers.
#[test]
fn former_experiment_is_not_a_part_of_the_report() {
    let mut stand = Stand::new("former");
    stand.forecast(1, &told, &choose, 60);
    stand.close(1, stand.settings.1, 60);
    stand.release(0);
    stand.release(1);
    let usual = trial_of(stand.settings.0.experiment.limits());
    let (old, event) = ("window-live-v1/operational/window-w1", "w15-c10-1");
    let entries = stand.log.read(evening(1)).unwrap().into_iter().map(|one| {
        let text = serde_json::to_string(&one.entry).unwrap();
        let text = text.replace(&evening(1).to_string(), &evening(0).to_string());
        let text = text.replace(&usual, old).replace("w15-c20-hut-1", event);
        serde_json::from_str::<OutingEntry>(&text).unwrap()
    });
    let entries: Vec<_> = entries.collect();
    stand.freeze(&entries, after(evening(0), 60));
    stand.measure(1, &[], &[], None);
    let report = stand.report([0, 1], evening(5), "report");
    let states = report.rows("evenings.csv", &[], &["state"]);
    assert_eq!(states, [["other_settings"], ["ok"]]);
    for name in ["forecasts.csv", "choices.csv"] {
        let text = report.text(name);
        assert!(!text.contains(event) && !text.contains(old), "{name}");
    }
    let first = evening(0).to_string();
    let cells = [("cutoff", first.as_str())];
    let rows = report.rows("forecasts.csv", &cells, &["code", "share", "fixed_at"]);
    assert_eq!(rows.len(), 207);
    assert!(rows.iter().all(|row| row[..] == ["other_settings", "", ""]));
    // Of the choices only the plan is left, not what the former one has chosen.
    let rows = report.rows("choices.csv", &cells, &["code", "chosen", "fixed_at"]);
    assert_eq!(rows.len(), 8);
    assert!(
        rows.iter()
            .all(|row| row[..] == ["other_settings", "missing", ""])
    );
}

/// Two evenings with the usual limits, then one with others in the same log.
#[test]
fn limits_reach_the_facts_and_part_the_series() {
    let mut stand = Stand::new("limits");
    for number in 0..2 {
        stand.work(number, &told, &choose);
    }
    let usual = stand.settings.clone();
    let experiment = &mut stand.settings.0.experiment;
    // Every calm gust is 5, and the warm hours are at -12.
    (experiment.min_gust_ms, experiment.max_cold_c) = (5.0, -11.5);
    stand.settings.1 = Sha256Digest::of(b"other limits");
    stand.work(2, &told, &choose);
    for number in 1..=3 {
        stand.measure(number, &[], &[], None);
    }
    let as_of = evening(7);
    let changed = stand.report([0, 2], as_of, "changed");
    stand.settings = usual;
    let usual = stand.report([0, 2], as_of, "usual");

    let states = |report: &Report| report.rows("evenings.csv", &[], &["state"]).concat();
    let other = "other_settings";
    assert_eq!(states(&changed), [other, other, "ok"]);
    assert_eq!(states(&usual), ["ok", "ok", other]);
    for (report, events, truth) in [
        (&changed, "w5-c11.5-hut-1", "yes"),
        (&usual, "w15-c20-hut-1", "no"),
    ] {
        let start = outing(3).start().to_string();
        for factor in ["wind", "cold"] {
            let cells = [("start", start.as_str()), ("factor", factor)];
            let mut rows = report.rows("facts.csv", &cells, &["outcome"]).concat();
            rows.dedup();
            assert_eq!(rows, [truth], "{factor}");
            let event = format!("{factor}/{events}");
            let cells = [("candidate", RAW), ("event", event.as_str())];
            assert!(!report.rows("forecasts.csv", &cells, &["share"]).is_empty());
        }
        // A share counts only where the evening is that of the same limits.
        for row in report.rows(
            "forecasts.csv",
            &[("candidate", RAW)],
            &["event", "code", "cutoff"],
        ) {
            assert!(row[0].ends_with(events), "{row:?}");
            let is_late = row[2] == evening(2).to_string();
            assert_eq!(row[1] == "ok", is_late == (truth == "yes"), "{row:?}");
        }
    }
    let manifest = changed.manifest();
    let told = ["min_gust_ms", "max_cold_c", "min_water_mm"].map(|name| manifest[name].as_f64());
    assert_eq!(told, [5.0, -11.5, 1.0].map(Some));
    let trial = manifest["trial"].as_str().unwrap();
    assert!(trial.ends_with("/window-w1-hut/w5-c11.5-hut-1"), "{trial}");
}

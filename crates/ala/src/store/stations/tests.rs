#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;

use super::*;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ala-stations-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn open(&self) -> Stations {
        Stations::open(&self.0, Mode::Shadow).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn at(text: &str) -> UtcInstant {
    format!("2026-12-29T{text}Z").parse().unwrap()
}

fn hour(number: u32) -> UtcHour {
    format!("2026-12-29T{number:02}:00:00Z").parse().unwrap()
}

fn source() -> SourceId {
    "isoc".parse().unwrap()
}

fn series(host: &str, field: &str) -> StationSeries {
    StationSeries {
        source: source(),
        station: "Adygene".to_owned(),
        channel: "helix".to_owned(),
        host: host.to_owned(),
        device: String::new(),
        field: field.to_owned(),
        unit: "degC".to_owned(),
    }
}

fn sample(time: &str, value: f64) -> StationSample {
    StationSample {
        observed_at: at(time),
        is_rounded: false,
        value: Some(value),
        qc: Quality::Ok,
    }
}

/// Of the hour before the arrival.
fn answer(arrival: u32, series: Vec<(StationSeries, Vec<StationSample>)>) -> StationAnswer {
    StationAnswer {
        source: source(),
        channel: "helix".to_owned(),
        fields: ["T", "P"].map(str::to_owned).into(),
        window: (hour(10).start(), hour(11).start()),
        series: series.into_iter().collect(),
        sha256: Sha256Digest::of(b"answer"),
        received_at: at(&format!("{arrival:02}:20:00")),
    }
}

fn temperatures(arrival: u32, samples: &[StationSample]) -> StationAnswer {
    answer(arrival, vec![(series("heidi", "T"), samples.to_vec())])
}

fn take(stations: &mut Stations, answer: &StationAnswer) -> Result<Taken, StationsError> {
    stations.accept(Origin::Live, answer, &Gone::new(), || {
        Some(answer.received_at)
    })
}

fn known(stations: &Stations, cutoff: u32) -> Vec<(Option<f64>, UtcInstant)> {
    stations.close(hour(cutoff)).unwrap();
    let window = (at("00:00:00"), at("23:59:59"));
    let known = stations.known_at(hour(cutoff), &source(), window).unwrap();
    let samples = known.into_values().flatten();
    samples
        .map(|one| (one.sample.value, one.ready_at))
        .collect()
}

/// The same rules as for the hut: other contents are a revision, and an earlier cutoff
/// never learns of it.
#[test]
fn corrections_are_revisions_and_repeats_are_not() {
    let dir = Dir::new("revisions");
    let mut stations = dir.open();
    let first = temperatures(11, &[sample("10:10:00.000000111", -5.0)]);
    assert!(stations.is_news(&first).unwrap());
    assert_eq!(take(&mut stations, &first).unwrap().new, 1);
    let first_known = known(&stations, 12);
    assert_eq!(first_known, [(Some(-5.0), at("11:20:00"))]);

    let repeat = temperatures(12, &[sample("10:10:00.000000111", -5.0)]);
    assert!(!stations.is_news(&repeat).unwrap());
    let taken = take(&mut stations, &repeat).unwrap();
    assert_eq!((taken.known, taken.new, taken.revised), (1, 0, 0));
    assert_eq!(known(&stations, 13), first_known);

    // Back to the first value is a correction too.
    for (arrival, value) in [(13, -6.0), (14, -5.0)] {
        let next = temperatures(arrival, &[sample("10:10:00.000000111", value)]);
        assert_eq!(take(&mut stations, &next).unwrap().revised, 1);
    }
    assert_eq!(known(&stations, 12), first_known);
    assert_eq!(known(&stations, 14), [(Some(-6.0), at("13:20:00"))]);
    assert_eq!(known(&stations, 15), [(Some(-5.0), at("14:20:00"))]);
    // The times survive a restart to the nanosecond.
    drop(stations);
    let window = (hour(10).start(), hour(11).start());
    let loaded = dir.open().loaded(&source(), window).unwrap();
    let times: Vec<_> = loaded.values().flatten().collect();
    assert_eq!(times[0].sample.observed_at, at("10:10:00.000000111"));
}

#[test]
fn late_answer_does_not_get_into_a_closed_cutoff() {
    let dir = Dir::new("late");
    let mut stations = dir.open();
    stations.close(hour(12)).unwrap();
    let late = temperatures(11, &[sample("10:10:00", -5.0)]);
    take(&mut stations, &late).unwrap();
    assert!(known(&stations, 12).is_empty());
    assert_eq!(known(&stations, 13).len(), 1);
    let window = (at("00:00:00"), at("23:00:00"));
    let open = stations.known_at(hour(14), &source(), window);
    assert!(matches!(open, Err(StationsError::CutoffOpen(_))));
}

#[test]
fn both_ends_of_the_asked_time_belong_to_it() {
    let dir = Dir::new("ends");
    let mut stations = dir.open();
    let mut both = temperatures(
        11,
        &[sample("10:00:00", -5.0), sample("10:00:00.000000001", -4.0)],
    );
    both.received_at = at("11:00:00");
    take(&mut stations, &both).unwrap();
    stations.close(hour(11)).unwrap();
    let all = (at("00:00:00"), at("23:00:00"));
    let known = |to| stations.known_at(hour(11), &source(), (all.0, to)).unwrap();
    assert_eq!(known(all.1).values().flatten().count(), 2);
    assert_eq!(known(at("10:00:00")).values().flatten().count(), 1);
}

/// Hosts, fields, units and instruments stay different series.
#[test]
fn series_are_never_joined() {
    let dir = Dir::new("series");
    let mut stations = dir.open();
    let mut device = series("heidi", "T");
    device.device = "sensor=2".to_owned();
    let mut unit = series("heidi", "T");
    unit.unit = "K".to_owned();
    let all = [
        series("heidi", "T"),
        series("iotdata", "T"),
        series("heidi", "P"),
        device,
        unit,
    ];
    let samples = |value| vec![sample("10:10:00", value)];
    let one = answer(
        11,
        all.iter()
            .cloned()
            .zip([1.0, 2.0, 3.0, 4.0, 5.0].map(samples))
            .collect(),
    );
    assert_eq!(take(&mut stations, &one).unwrap().new, 5);
    let loaded = stations.loaded(&source(), one.window).unwrap();
    assert_eq!(loaded.len(), 5);
    for (series, value) in all.iter().zip([1.0, 2.0, 3.0, 4.0, 5.0]) {
        assert_eq!(loaded[series][0].sample.value, Some(value));
    }
}

/// A measurement that is gone leaves neither silently nor at the first sign.
#[test]
fn vanished_measurement_is_withdrawn_only_when_confirmed() {
    let dir = Dir::new("vanished");
    let mut stations = dir.open();
    let (stays, goes) = (sample("10:10:00", -5.0), sample("10:20:00", -5.5));
    take(&mut stations, &temperatures(11, &[stays, goes])).unwrap();
    stations.close(hour(12)).unwrap();
    for less in [temperatures(12, &[stays]), answer(12, Vec::new())] {
        assert!(stations.is_news(&less).unwrap());
        let refused = take(&mut stations, &less);
        assert!(matches!(refused, Err(StationsError::Vanished(_))));
    }
    assert_eq!(known(&stations, 13).len(), 2);

    let less = temperatures(13, &[stays]);
    let gone = stations.missing_in(&less).unwrap();
    assert_eq!(gone, [(series("heidi", "T"), goes.observed_at)].into());
    // What the other answer still had is not confirmed.
    let nothing = answer(13, Vec::new());
    let refused = stations.accept(Origin::Live, &nothing, &gone, || Some(less.received_at));
    assert!(matches!(refused, Err(StationsError::Vanished(1))));
    let taken = stations.accept(Origin::Live, &less, &gone, || Some(less.received_at));
    assert_eq!(taken.unwrap().withdrawn, 1);
    let gap = [(Some(-5.0), at("11:20:00")), (None, at("13:20:00"))];
    assert_eq!(known(&stations, 14), gap);
    assert_eq!(known(&stations, 13)[1].0, Some(-5.5));
    // It is not withdrawn again, and it may come back.
    assert!(!stations.is_news(&temperatures(14, &[stays])).unwrap());
    let back = take(&mut stations, &temperatures(14, &[stays, goes]));
    assert_eq!(back.unwrap().revised, 1);

    // Another precision of the times proves nothing.
    let rounded = StationSample {
        is_rounded: true,
        ..stays
    };
    let taken = take(&mut stations, &temperatures(15, &[rounded])).unwrap();
    assert_eq!(taken.withdrawn, 0);
}

/// Silence is covered, a question without an answer is not.
#[test]
fn holes_are_what_was_never_answered() {
    let dir = Dir::new("holes");
    let mut stations = dir.open();
    let mut cover = |from, to| {
        let mut one = answer(23, Vec::new());
        one.window = (hour(from).start(), hour(to).start());
        take(&mut stations, &one).unwrap();
    };
    cover(5, 6);
    cover(8, 10);
    cover(12, 13);
    // Joined with both neighbours.
    cover(6, 7);
    cover(9, 12);
    let fields = answer(23, Vec::new()).fields;
    let holes = |channel: &str, fields: &BTreeSet<String>| {
        let window = (hour(4).start(), hour(15).start());
        let holes = stations.holes(&source(), channel, fields, window);
        let number = |time: UtcSecond| (time.unix() - hour(0).start().unix()) / 3600;
        let holes = holes.unwrap().into_iter();
        holes
            .map(|(from, to)| (number(from), number(to)))
            .collect::<Vec<_>>()
    };
    assert_eq!(holes("helix", &fields), [(4, 5), (7, 8), (13, 15)]);
    // Another question was never asked.
    assert_eq!(holes("wind", &fields), [(4, 15)]);
    assert_eq!(holes("helix", &["T".to_owned()].into()), [(4, 15)]);
    let from = |channel| stations.covered_from(&source(), channel, &fields).unwrap();
    assert_eq!(from("helix"), Some(hour(5).start()));
    assert_eq!(from("wind"), None);
}

#[test]
fn wrong_answers_leave_no_trace() {
    let dir = Dir::new("wrong");
    let mut stations = dir.open();
    let good = sample("10:10:00", 1.0);
    let missing = StationSample {
        value: None,
        ..good
    };
    let infinite = sample("10:10:00", f64::INFINITY);
    let mut foreign = temperatures(11, &[good]);
    foreign.fields.remove("T");
    let mut early = temperatures(11, &[good]);
    early.received_at = at("10:59:59");
    let mut answers = vec![foreign, early];
    for samples in [
        &[good, good][..],
        &[sample("10:20:00", 1.0), good],
        &[missing],
        &[infinite],
        &[sample("11:00:00", 1.0)],
        &[sample("09:59:59.999999999", 1.0)],
    ] {
        answers.push(temperatures(11, samples));
    }
    for one in &answers {
        assert!(
            matches!(take(&mut stations, one), Err(StationsError::Answer(_))),
            "{one:?}"
        );
    }
    let one = temperatures(11, &[good]);
    let demo = stations.accept(Origin::Demo, &one, &Gone::new(), || Some(one.received_at));
    assert!(matches!(demo, Err(StationsError::WrongOrigin(..))));
    let blind = stations.accept(Origin::Live, &one, &Gone::new(), || None);
    assert!(matches!(blind, Err(StationsError::Clock)));
    assert!(known(&stations, 12).is_empty());
    assert_eq!(
        stations
            .covered_from(&source(), "helix", &one.fields)
            .unwrap(),
        None
    );
}

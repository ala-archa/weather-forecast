//! What the reports of Ala-Archa say about the weather: J05 of the addendum about weather
//! windows. The reports are made up, those of the archive are read in the valley.

#![allow(clippy::unwrap_used)]

use ala::core::at_least;
use ala::domain::{
    Gap, Interval, Quality, Reading, Sha256Digest, StationSample, StationSeries, UtcInstant,
};
use ala::ingest::LabelError;
use ala::ingest::wis2::{
    Amount, BlockMark, Evidence, PastWeather, PeriodReason, Precipitation, WIS2, WeatherReport,
    block_marks, measured_amount, weather_reports,
};
use ala::store::{KnownSample, KnownSeries};

const ALA_ARCHA: &str = "0-417-0-38486";
const PRESENT: &str = "present_weather";
const RAIN: &str = "total_precipitation_or_total_water_equivalent";
const ABSENT: Gap = Gap::Absent;
const SNOWFALL: &str = "CONTINUOUS FALL OF SNOWFLAKES";
const SNOW: &str = "SNOW, OR RAIN AND SNOW MIXED";
const CLOUDS: &str = "CLOUD COVERING MORE THAN 1/2 OF THE SKY THROUGHOUT THE APPROPRIATE PERIOD";

fn at(text: &str) -> UtcInstant {
    format!("2026-12-29T{text}:00Z").parse().unwrap()
}

/// Reports as the store gives them, every part has come at 13:00 unless told otherwise.
#[derive(Default)]
struct Reports {
    known: KnownSeries,
    parts: i64,
}

impl Reports {
    fn add(&mut self, field: &str, sample: StationSample) -> &mut KnownSample {
        let is_code = sample.value.is_none();
        let series = StationSeries {
            source: WIS2.parse().unwrap(),
            station: "Ala-Archa".to_owned(),
            channel: ALA_ARCHA.to_owned(),
            host: String::new(),
            device: String::new(),
            field: field.to_owned(),
            unit: if is_code { "CODE TABLE" } else { "kg m-2" }.to_owned(),
        };
        self.parts += 1;
        let samples = self.known.entry(series).or_default();
        samples.push(KnownSample {
            sample,
            revision: self.parts,
            answer: Sha256Digest::of(b"answer"),
            received_at: at("13:00"),
            ready_at: at("13:00"),
        });
        samples.last_mut().unwrap()
    }

    fn code(&mut self, field: &str, time: &str, since: Option<&str>, text: &str) {
        self.add(field, part(time, since, None, Some(text)));
    }

    fn amount(&mut self, time: &str, since: Option<&str>, value: f64) {
        self.add(RAIN, part(time, since, Some(value), None));
    }

    fn read(&self) -> Vec<WeatherReport> {
        weather_reports("2026-12-29T14:00:00Z".parse().unwrap(), &self.known).unwrap()
    }

    fn only(&self) -> WeatherReport {
        let [report] = self.read().try_into().unwrap();
        report
    }
}

fn part(time: &str, since: Option<&str>, value: Option<f64>, text: Option<&str>) -> StationSample {
    StationSample {
        observed_at: at(time),
        since: since.map(at),
        is_rounded: false,
        value,
        text: text.map(str::to_owned),
        message: None,
        qc: Quality::Ok,
    }
}

/// 09 at the hut is 03 UTC.
#[test]
fn j05_mark_at_nine_stays_when_the_report_of_twelve_is_absent() {
    let mut reports = Reports::default();
    reports.code(PRESENT, "03:00", None, SNOWFALL);
    let report = reports.only();
    assert_eq!(report.observed_at, at("03:00"));
    let present = report.present.usable().unwrap();
    assert_eq!(present.precipitation, Precipitation::Now);
    // The strength of the snowfall is not told.
    assert_eq!(present.codes, [71, 73, 75]);
    assert_eq!(report.past, [Reading::Missing(ABSENT); 2]);
}

#[test]
fn j05_past_weather_alone_tells_neither_the_hour_nor_the_snow_of_now() {
    let mut reports = Reports::default();
    reports.code("past_weather1", "06:00", Some("05:00"), SNOW);
    reports.code("past_weather2", "06:00", Some("05:00"), CLOUDS);
    let report = reports.only();
    assert_eq!(report.present, Reading::Missing(ABSENT));
    let first = PastWeather {
        code: 7,
        is_wet: true,
        since: at("00:00"),
        reason: PeriodReason::HourOfReport,
        told_since: Some(at("05:00")),
    };
    assert_eq!(report.past[0], Reading::Valid(first));
    let second = PastWeather {
        code: 2,
        is_wet: false,
        ..first
    };
    assert_eq!(report.past[1], Reading::Valid(second));
}

#[test]
fn j05_period_of_the_past_weather_follows_the_hour_of_the_report() {
    let since = |time: &str, told: Option<&str>| {
        let mut reports = Reports::default();
        reports.code("past_weather1", time, told, "SHOWER(S)");
        let past = reports.only().past[0];
        past.usable().map(|one| (one.since, one.reason))
    };
    let by_rule = PeriodReason::HourOfReport;
    assert_eq!(since("12:00", Some("11:00")), Some((at("06:00"), by_rule)));
    assert_eq!(since("12:00", None), Some((at("06:00"), by_rule)));
    assert_eq!(since("09:00", Some("08:00")), Some((at("06:00"), by_rule)));
    let told = PeriodReason::Told;
    assert_eq!(since("12:00", Some("06:00")), Some((at("06:00"), told)));
    assert_eq!(since("09:00", Some("06:00")), Some((at("06:00"), told)));
    // Not a period that anybody has explained.
    assert_eq!(since("12:00", Some("09:00")), None);
    assert_eq!(since("09:00", Some("03:00")), None);
    assert_eq!(since("10:00", Some("09:00")), None);
    assert_eq!(since("12:01", Some("11:01")), None);
}

#[test]
fn j05_past_weather_is_wet_from_drizzle_to_showers() {
    for (text, expected) in [
        ("FOG OR ICE FOG OR THICK HAZE", (4, false)),
        ("DRIZZLE", (5, true)),
        ("RAIN", (6, true)),
        (SNOW, (7, true)),
        ("SHOWER(S)", (8, true)),
        // It may have been dry.
        ("THUNDERSTORM(S) WITH OR WITHOUT PRECIPITATION", (9, false)),
    ] {
        let mut reports = Reports::default();
        reports.code("past_weather1", "06:00", None, text);
        let past = reports.only().past[0];
        let past = past.usable().unwrap();
        assert_eq!((past.code, past.is_wet), expected, "{text}");
    }
}

#[test]
fn j05_silence_and_unknown_words_are_not_dry() {
    let present = |text: &str| {
        let mut reports = Reports::default();
        reports.code(PRESENT, "03:00", None, text);
        reports.only().present
    };
    let invalid = Reading::Missing(Gap::Invalid);
    assert_eq!(present("PRECIPITATION"), invalid);
    assert_eq!(present("Snow"), invalid);
    let when = |text: &str| present(text).usable().unwrap().precipitation;
    assert_eq!(
        when("STATE OF SKY ON THE WHOLE UNCHANGED"),
        Precipitation::None
    );
    assert_eq!(when("SNOW"), Precipitation::Recent);

    // An empty report is there and says nothing.
    let mut nil = Reports::default();
    let one = nil.add(PRESENT, part("03:00", None, None, None));
    one.sample.qc = Quality::Missing;
    let report = nil.only();
    assert_eq!(report.present, Reading::Missing(ABSENT));
    assert!(report.amounts.is_empty());

    let mut unknown = Reports::default();
    unknown.code("past_weather1", "06:00", Some("05:00"), "PRECIPITATION");
    assert_eq!(unknown.only().past[0], Reading::Missing(Gap::Invalid));
}

#[test]
fn j05_two_different_codes_are_a_conflict() {
    let mut reports = Reports::default();
    reports.code(PRESENT, "03:00", None, SNOWFALL);
    let (mut series, samples) = reports.known.first_key_value().map(clone).unwrap();
    series.device = "layer 2".to_owned();
    reports.known.insert(series.clone(), samples);
    assert!(reports.only().present.usable().is_some());
    reports.known.get_mut(&series).unwrap()[0].sample.text = Some("SNOW".to_owned());
    assert_eq!(reports.only().present, Reading::Missing(Gap::Invalid));
}

fn clone(
    (series, samples): (&StationSeries, &Vec<KnownSample>),
) -> (StationSeries, Vec<KnownSample>) {
    (series.clone(), samples.clone())
}

#[test]
fn j05_amounts_keep_their_length() {
    let mut reports = Reports::default();
    reports.amount("03:00", None, 4.0);
    reports.amount("03:00", Some("00:00"), 0.0);
    reports.amount("03:00", Some("01:00"), -0.1);
    reports.amount("03:00", Some("02:00"), 3.0);
    let expected = [
        (None, Reading::Missing(Gap::Invalid)),
        (Some(at("00:00")), Reading::Valid(Amount::ZeroOrTrace)),
        (Some(at("01:00")), Reading::Valid(Amount::Trace)),
        (Some(at("02:00")), Reading::Valid(Amount::Millimetres(3.0))),
    ];
    assert_eq!(reports.only().amounts, expected);
}

#[test]
fn j05_only_the_reports_of_the_station_in_wis2_count() {
    let mut reports = Reports::default();
    reports.code(PRESENT, "03:00", None, SNOWFALL);
    let (series, mut samples) = reports.known.first_key_value().map(clone).unwrap();
    // At its own time, otherwise a foreign report would hide behind ours.
    for (source, channel, time) in [
        ("ogimet", ALA_ARCHA, "06:00"),
        (WIS2, "0-417-0-38355", "09:00"),
    ] {
        samples[0].sample.observed_at = at(time);
        let mut other = series.clone();
        other.source = source.parse().unwrap();
        other.channel = channel.to_owned();
        reports.known.insert(other, samples.clone());
    }
    assert_eq!(reports.only().observed_at, at("03:00"));
}

#[test]
fn j05_report_knows_its_last_change_and_keeps_to_the_cutoff() {
    let mut reports = Reports::default();
    reports.code(PRESENT, "03:00", None, SNOWFALL);
    let gone = reports.add(PRESENT, part("06:00", None, None, None));
    gone.sample.qc = Quality::Missing;
    gone.ready_at = at("13:30");
    gone.revision = 7;
    reports.code("past_weather1", "06:00", Some("05:00"), SNOW);
    let [first, second] = reports.read().try_into().unwrap();
    assert_eq!((first.revision, first.ready_at), (1, at("13:00")));
    // What was withdrawn does not come back and still counts as a change.
    assert_eq!(second.present, Reading::Missing(ABSENT));
    assert!(second.past[0].usable().is_some());
    assert_eq!((second.revision, second.ready_at), (7, at("13:30")));

    let early = "2026-12-29T13:00:00Z".parse().unwrap();
    let error = weather_reports(early, &reports.known).unwrap_err();
    assert_eq!(error, LabelError::AfterCutoff);
}

const SKY: &str = "STATE OF SKY ON THE WHOLE UNCHANGED";

fn window(from: &str, to: &str) -> Interval {
    Interval::new(at(from).second(), at(to).second()).unwrap()
}

/// The first outing half, 06-12 at the hut.
fn morning(reports: &Reports) -> BlockMark {
    let marks = block_marks(window("00:00", "06:00"), &reports.read()).unwrap();
    let [mark] = marks.try_into().unwrap();
    mark
}

/// Both reports of the morning tell of a dry time.
fn dry_morning() -> Reports {
    let mut reports = Reports::default();
    reports.code(PRESENT, "03:00", None, SKY);
    reports.code(PRESENT, "06:00", None, SKY);
    reports.code("past_weather1", "06:00", Some("05:00"), CLOUDS);
    reports.code("past_weather2", "06:00", Some("05:00"), CLOUDS);
    reports
}

#[test]
fn j05_one_mark_is_a_yes_even_when_the_other_report_is_absent() {
    let mut reports = Reports::default();
    reports.code(PRESENT, "03:00", None, SNOWFALL);
    let mark = morning(&reports);
    assert_eq!(mark.marks, [(at("03:00").second(), Evidence::Now)]);
    assert_eq!((mark.outcome(), mark.is_complete), (Some(true), false));
    assert_eq!((mark.revision, mark.ready_at), (Some(1), Some(at("13:00"))));

    let mut past = Reports::default();
    past.code("past_weather1", "06:00", Some("05:00"), SNOW);
    let mark = morning(&past);
    // Neither the hour nor the snow of now.
    assert_eq!(mark.marks, [(at("06:00").second(), Evidence::Past)]);
    assert_eq!((mark.outcome(), mark.is_complete), (Some(true), false));
}

#[test]
fn j05_no_needs_both_reports_and_all_their_codes() {
    let whole = morning(&dry_morning());
    assert_eq!((whole.outcome(), whole.is_complete), (Some(false), true));
    let parts = [
        (PRESENT, "03:00"),
        (PRESENT, "06:00"),
        ("past_weather1", "06:00"),
        ("past_weather2", "06:00"),
    ];
    for (field, time) in parts {
        // Silent, then with words that nobody knows.
        for text in [None, Some("PRECIPITATION")] {
            let mut reports = dry_morning();
            for (series, samples) in &mut reports.known {
                for one in samples.iter_mut() {
                    if series.field == field && one.sample.observed_at == at(time) {
                        one.sample.text = text.map(str::to_owned);
                        if text.is_none() {
                            one.sample.qc = Quality::Missing;
                        }
                    }
                }
            }
            let mark = morning(&reports);
            assert_eq!(mark.outcome(), None, "{field} {time} {text:?}");
        }
    }
    assert_eq!(morning(&Reports::default()).outcome(), None);
}

#[test]
fn j05_recent_weather_counts_and_stays_apart() {
    let mut reports = dry_morning();
    reports.code(PRESENT, "09:00", None, "SNOW");
    reports.code(PRESENT, "12:00", None, SNOWFALL);
    reports.code("past_weather1", "12:00", Some("11:00"), SNOW);
    let marks = block_marks(window("00:00", "12:00"), &reports.read()).unwrap();
    let outcomes = marks.iter().map(BlockMark::outcome).collect::<Vec<_>>();
    assert_eq!(outcomes, [Some(false), Some(true)]);
    let noon = at("12:00").second();
    assert_eq!(
        marks[1].marks,
        [
            (at("09:00").second(), Evidence::Recent),
            (noon, Evidence::Now),
            (noon, Evidence::Past),
        ]
    );
    assert_eq!(at_least(1, &outcomes), Some(true));
    // The report at the very beginning belongs to the block before it.
    let mut before = Reports::default();
    before.code(PRESENT, "00:00", None, SNOWFALL);
    assert_eq!(morning(&before).marks, []);
}

#[test]
fn j13_dry_morning_does_not_tell_of_the_day() {
    let marks = block_marks(window("00:00", "12:00"), &dry_morning().read()).unwrap();
    let outcomes = marks.iter().map(BlockMark::outcome).collect::<Vec<_>>();
    assert_eq!(outcomes, [Some(false), None]);
    assert_eq!(at_least(1, &outcomes), None);
}

#[test]
fn blocks_end_at_the_main_times() {
    let blocks = |from, to| Some(block_marks(window(from, to), &[])?.len());
    assert_eq!(blocks("00:00", "18:00"), Some(3));
    assert_eq!(blocks("06:00", "12:00"), Some(1));
    assert_eq!(blocks("03:00", "09:00"), None);
    assert_eq!(blocks("00:00", "09:00"), None);
}

#[test]
fn j05_amount_needs_the_same_ends_and_says_nothing_of_the_mark() {
    let measured = |since, value| {
        let mut reports = Reports::default();
        reports.amount("12:00", since, value);
        let read = reports.read();
        let marks = block_marks(window("00:00", "12:00"), &read).unwrap();
        assert!(marks.iter().all(|one| one.outcome().is_none()));
        measured_amount(window("00:00", "12:00"), &read)
    };
    let (absent, invalid) = (Reading::Missing(ABSENT), Reading::Missing(Gap::Invalid));
    assert_eq!(measured(Some("00:00"), 3.0), Reading::Valid(3.0));
    assert_eq!(measured(Some("03:00"), 3.0), absent);
    assert_eq!(measured(None, 3.0), absent);
    // Nothing or a trace, it is not told which.
    assert_eq!(measured(Some("00:00"), 0.0), invalid);
    assert_eq!(measured(Some("00:00"), -0.1), invalid);

    let mut later = Reports::default();
    later.amount("13:00", Some("00:00"), 3.0);
    let read = later.read();
    assert_eq!(measured_amount(window("00:00", "12:00"), &read), absent);
    let mut twice = Reports::default();
    twice.amount("12:00", Some("00:00"), 3.0);
    twice.amount("12:00", Some("00:00"), 4.0);
    let read = twice.read();
    assert_eq!(measured_amount(window("00:00", "12:00"), &read), invalid);
}

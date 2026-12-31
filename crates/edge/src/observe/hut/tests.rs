#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

const FIXTURE: &[u8] =
    include_bytes!("../../../../../doc/ala-archa-rust-spec-v1.0/inputs/prometheus.synthetic.json");
/// Time of the first sample of the fixture.
const START: i64 = 1_798_502_400;

fn window(from: i64, to: i64) -> Window {
    let second = |offset| UtcSecond::from_unix(START + offset).unwrap();
    Window {
        from: second(from),
        to: second(to),
    }
}

/// Key, seconds since the start, value and quality.
type Row = (String, i64, Option<f64>, String);

fn rows(observations: &[Observation]) -> Vec<Row> {
    observations
        .iter()
        .map(|one| {
            (
                one.key.to_string(),
                one.observed_at.unwrap().second().unix() - START,
                one.measured.value(),
                one.measured.quality().to_string(),
            )
        })
        .collect()
}

fn row(key: &str, time: i64, value: Option<f64>, quality: &str) -> Row {
    (key.to_owned(), time, value, quality.to_owned())
}

fn answer(series: &[(&str, &[(f64, &str)])]) -> Vec<u8> {
    let result: Vec<_> = series
        .iter()
        .map(|(name, values)| {
            serde_json::json!({"metric": {"__name__": name, "instance": "a"}, "values": values})
        })
        .collect();
    let data = serde_json::json!({"resultType": "matrix", "result": result});
    serde_json::json!({"status": "success", "data": data})
        .to_string()
        .into_bytes()
}

#[test]
fn fixture_gives_one_pressure_and_no_derived_values() {
    let found = observations(FIXTURE, window(-1, 900), true).unwrap();
    let units: Vec<_> = found.iter().map(|one| one.unit.to_string()).collect();
    assert_eq!(units[0], "degC");
    assert!(found.iter().all(|one| one.source.to_string() == "hut"));
    let expected = [
        row("bsbmp_temp_celsius", 0, Some(-13.2), "ok"),
        row("bsbmp_temp_celsius", 60, Some(-13.2), "ok"),
        row("bsbmp_temp_celsius", 180, Some(-13.3), "ok"),
        row("bsbmp_temp_celsius", 240, None, "invalid"),
        row("bsbmp_pressure_pascal", 0, Some(66_950.0), "ok"),
        row("bsbmp_pressure_pascal", 60, Some(66_960.0), "ok"),
        // There are no pascals at this time.
        row("bsbmp_pressure_mmhg", 180, Some(502.3), "ok"),
        row("bsbmp_humidity_percent", 0, Some(100.0), "ok"),
        row("bsbmp_humidity_percent", 60, Some(100.0), "ok"),
        row("bsbmp_humidity_percent", 180, Some(100.0), "ok"),
        row("veml7700_lux", 0, Some(0.0), "ok"),
    ];
    assert_eq!(rows(&found), expected);
    // The beginning of a window belongs to the one before.
    let later = observations(FIXTURE, window(0, 60), true).unwrap();
    assert!(rows(&later).iter().all(|(_, time, ..)| *time == 60));
}

#[test]
fn second_pressure_checks_the_first_one() {
    let at = |offset: i64| (START + offset) as f64;
    let pascals = [
        (at(1), "67000"),
        (at(2), "67000"),
        (at(3), "NaN"),
        (at(4), "67000"),
    ];
    // 67000 Pa are 502.54 mmHg.
    let mmhg = [
        (at(1), "502.5"),
        (at(2), "504"),
        (at(3), "502.5"),
        (at(4), "NaN"),
    ];
    let answer = answer(&[(MMHG, &mmhg), (PASCAL, &pascals)]);
    let found = observations(&answer, window(0, 60), true).unwrap();
    let expected = [
        row(PASCAL, 1, Some(67_000.0), "ok"),
        row(PASCAL, 2, Some(67_000.0), "suspect"),
        row(PASCAL, 3, None, "invalid"),
        row(PASCAL, 4, Some(67_000.0), "ok"),
        row(MMHG, 3, Some(502.5), "ok"),
    ];
    assert_eq!(rows(&found), expected);
}

#[test]
fn values_and_times_are_checked() {
    let at = |offset: f64| START as f64 + offset;
    let values = [
        (at(1.761), "-70"),
        (at(2.0), "-70.01"),
        (at(3.0), "55.01"),
        (at(4.0), "+Inf"),
        (at(5.0), "cold"),
        (-5.0, "1"),
        (1e300, "1"),
    ];
    let answer = answer(&[("bsbmp_temp_celsius", &values)]);
    let found = observations(&answer, window(0, 60), true).unwrap();
    let time = found[0].observed_at.unwrap().to_string();
    assert_eq!(time, "2026-12-29T00:00:01.761Z");
    let judged: Vec<_> = rows(&found)
        .into_iter()
        .map(|(_, _, value, quality)| (value, quality))
        .collect();
    let invalid = |value| (value, "invalid".to_owned());
    let expected = [
        (Some(-70.0), "ok".to_owned()),
        invalid(Some(-70.01)),
        invalid(Some(55.01)),
        invalid(None),
        invalid(None),
    ];
    assert_eq!(judged, expected);
}

#[test]
fn unclear_answers_are_refused() {
    let one: &[(f64, &str)] = &[(START as f64, "1")];
    let twice = answer(&[("bsbmp_temp_celsius", one), ("bsbmp_temp_celsius", one)]);
    let refused = observations(&twice, window(-1, 60), true);
    assert!(matches!(refused, Err(AnswerError::Ambiguous(name)) if name == "bsbmp_temp_celsius"));
    for text in [
        r#"{"status":"error","errorType":"bad_data","error":"x"}"#,
        r#"{"status":"success","data":{"resultType":"vector","result":[]}}"#,
    ] {
        let refused = observations(text.as_bytes(), window(-1, 60), true);
        assert!(matches!(refused, Err(AnswerError::Refused)), "{text}");
    }
    assert!(matches!(
        observations(b"<html>", window(-1, 60), true),
        Err(AnswerError::Json(_))
    ));
    // Wrong labels give an empty answer. In the past the station may have been off.
    let before: &[(f64, &str)] = &[(START as f64 - 100.0, "1")];
    for nothing in [answer(&[]), answer(&[("bsbmp_temp_celsius", before)])] {
        let refused = observations(&nothing, window(-1, 60), true);
        assert!(matches!(refused, Err(AnswerError::Nothing)));
        assert!(
            observations(&nothing, window(-1, 60), false)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn labels_cannot_change_the_question() {
    let question = question(Some(r#"a"} or up{x="\"#), Some("node"), window(0, 900));
    let expected = r#"{__name__=~"bsbmp_temp_celsius|bsbmp_pressure_pascal|bsbmp_pressure_mmhg|bsbmp_humidity_percent|veml7700_lux|veml7700_white",instance="a\"} or up{x=\"\\",job="node"}[4650s]"#;
    assert_eq!(question, expected);
}

#[test]
fn new_labels_continue_the_same_series() {
    let at = |offset: i64| (START + offset) as f64;
    let (one, other) = ([(at(1), "1"), (at(2), "2")], [(at(3), "3"), (at(4), "4")]);
    let name = "bsbmp_temp_celsius";
    let both = answer(&[(name, &other), (name, &one)]);
    let found = observations(&both, window(0, 60), true).unwrap();
    let values: Vec<_> = found
        .iter()
        .map(|one| one.measured.value().unwrap())
        .collect();
    assert_eq!(values, [1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn pressures_of_one_reading_may_have_close_times() {
    let at = |offset: f64| START as f64 + offset;
    let answer = answer(&[
        (PASCAL, &[(at(1.0), "67000"), (at(20.0), "67000")]),
        (MMHG, &[(at(1.9), "502.5"), (at(21.0), "502.5")]),
    ]);
    let found = observations(&answer, window(0, 60), true).unwrap();
    let mmhg: Vec<_> = rows(&found)
        .into_iter()
        .filter(|row| row.0 == MMHG)
        .collect();
    assert_eq!(mmhg, [row(MMHG, 21, Some(502.5), "ok")]);
}

#[test]
fn humidity_is_stuck_after_an_hour_without_changes() {
    type Values = Vec<(f64, &'static str)>;
    let suspicious = |values: &Values, from: i64| {
        let answer = answer(&[(HUMIDITY, values)]);
        let found = observations(&answer, window(from, 4000), true).unwrap();
        rows(&found)
            .into_iter()
            .filter(|(.., quality)| quality == "suspect")
            .map(|(_, time, ..)| time)
            .collect::<Vec<_>>()
    };
    let at = |offset: i64| (START + offset) as f64;
    let steady: Values = (0..=25).map(|n| (at(n * 150), "100")).collect();
    assert_eq!(suspicious(&steady, 0), [3600, 3750]);
    // Values before the window count as well.
    assert_eq!(suspicious(&steady, 3700), [3750]);
    // A pause, another value and a value that is not a number begin a new row.
    let mut paused = steady.clone();
    paused.remove(12);
    let mut changed = steady.clone();
    changed[12].1 = "99.9";
    let mut broken = steady.clone();
    broken[12].1 = "NaN";
    for values in [paused, changed, broken] {
        assert!(suspicious(&values, 0).is_empty());
    }
}

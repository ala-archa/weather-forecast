//! Thunderstorms and precipitation in the cold in the reports of an observer: J26 of the
//! addendum about weather windows. The reports are made up.

#![allow(clippy::unwrap_used)]

use ala::core::{ColdRain, Drift, Loss, MEMBERS, Outing, Votes, Window};
use ala::domain::{Gap, Interval, Reading, Sha256Digest, UtcInstant, UtcOffset, UtcSecond};
use ala::ingest::wis2::{PastWeather, PeriodReason, Precipitation, PresentWeather, WeatherReport};
use ala::ingest::{
    Refusal, StormRule, StormSignal, Truth, WeatherCodes, cold_and_wet_marks, is_called_off,
    is_cold_and_wet,
};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

fn time(hour: i64) -> UtcSecond {
    let day: UtcSecond = "2026-11-11T00:00:00Z".parse().unwrap();
    day.checked_add(hour * 3600).unwrap()
}

fn window(from: i64, to: i64) -> Interval {
    Interval::new(time(from), time(to)).unwrap()
}

/// By the rules of now, of the last hour and with the past weather.
fn storms(codes: &WeatherCodes) -> [Option<bool>; 3] {
    StormRule::ALL.map(|rule| rule.answer(codes))
}

fn synop(group: &str) -> WeatherCodes {
    WeatherCodes::of_synop(Some(1), group)
}

const YES: Option<bool> = Some(true);
const NO: Option<bool> = Some(false);

#[test]
fn j26_present_recent_and_past_storms_are_three_answers() {
    for ww in [17, 95, 96, 99] {
        assert_eq!(storms(&synop(&format!("7{ww}22"))), [YES; 3], "{ww}");
    }
    for ww in [29, 91, 94] {
        assert_eq!(storms(&synop(&format!("7{ww}22"))), [NO, YES, YES], "{ww}");
    }
    for ww in ["02", "16", "18", "28", "80", "90"] {
        assert_eq!(storms(&synop(&format!("7{ww}82"))), [NO; 3], "{ww}");
    }
    // Only the past weather has it, in either of its codes.
    assert_eq!(storms(&synop("78098")), [NO, NO, YES]);
    assert_eq!(storms(&synop("78089")), [NO, NO, YES]);
}

#[test]
fn j26_storm_is_not_denied_by_what_is_not_known() {
    assert_eq!(storms(&synop("780//")), [NO, NO, None]);
    assert_eq!(storms(&synop("7808/")), [NO, NO, None]);
    assert_eq!(storms(&synop("7809/")), [NO, NO, YES]);
    assert_eq!(storms(&synop("7//22")), [None; 3]);
    assert_eq!(storms(&synop("7//92")), [None, None, YES]);
    assert_eq!(storms(&synop("717//")), [YES; 3]);
    // Nothing to report is an answer, a group that is lost or not looked for is none.
    assert_eq!(storms(&WeatherCodes::of_synop(Some(2), "")), [NO; 3]);
    let broken = [(1, ""), (2, "78022"), (3, ""), (1, "7802"), (1, "88022")];
    for (ix, group) in broken {
        let codes = WeatherCodes::of_synop(Some(ix), group);
        assert_eq!(storms(&codes), [None; 3], "{ix} {group}");
        assert_eq!(codes.precipitation(), None);
    }
    assert_eq!(storms(&WeatherCodes::of_synop(None, "")), [None; 3]);
    // The words of the source fit a storm and something else.
    let unclear = WeatherCodes {
        present: Some(vec![90, 95]),
        past: vec![Some(2); 2],
    };
    assert_eq!(storms(&unclear), [None; 3]);
}

fn report(hour: i64, codes: Option<&'static [u8]>, past: [Option<u8>; 2]) -> WeatherReport {
    let observed_at = UtcInstant::from(time(hour));
    let absent = || Reading::Missing(Gap::Absent);
    WeatherReport {
        observed_at,
        present: codes.map_or_else(absent, |codes| {
            Reading::Valid(PresentWeather {
                codes,
                precipitation: Precipitation::of_code(codes[0]).unwrap(),
            })
        }),
        past: past.map(|code| {
            code.map_or(Reading::Missing(Gap::Absent), |code| {
                Reading::Valid(PastWeather {
                    code,
                    is_wet: (5..=8).contains(&code),
                    since: UtcInstant::from(time(hour - 3)),
                    reason: PeriodReason::Told,
                    told_since: None,
                })
            })
        }),
        amounts: Vec::new(),
        revision: 1,
        ready_at: observed_at,
    }
}

#[test]
fn j26_report_of_wis2_never_denies_a_storm_by_silence() {
    let told = |codes, past| storms(&WeatherCodes::from(&report(3, codes, past)));
    assert_eq!(told(None, [None; 2]), [None; 3]);
    assert_eq!(told(None, [Some(9), None]), [None, None, YES]);
    assert_eq!(told(Some(&[95]), [None; 2]), [YES; 3]);
    assert_eq!(told(Some(&[61, 63, 65]), [None; 2]), [NO, NO, None]);
    assert_eq!(told(Some(&[2]), [Some(2); 2]), [NO; 3]);
}

#[test]
fn j26_recent_snow_is_not_snow_of_now() {
    // The 11th of November at 12 UTC.
    let recent = synop("72277").precipitation();
    assert_eq!(recent, Some(Precipitation::Recent));
    assert_eq!(is_cold_and_wet(recent, Some(-4.7)), NO);
    let snow = synop("77177").precipitation();
    assert_eq!(is_cold_and_wet(snow, Some(0.0)), YES);
    assert_eq!(is_cold_and_wet(snow, Some(0.1)), NO);
    let dry = WeatherCodes::of_synop(Some(2), "").precipitation();
    assert_eq!(is_cold_and_wet(dry, Some(-9.0)), NO);
    // The past weather does not tell of this moment.
    assert_eq!(synop("70277").precipitation(), Some(Precipitation::None));
    // A code that the station has never used is not a dry one.
    assert_eq!(synop("71022").precipitation(), None);
    for unknown in [(None, Some(-5.0)), (snow, None), (dry, None), (None, None)] {
        assert_eq!(is_cold_and_wet(unknown.0, unknown.1), None);
    }
}

fn temperature(hour: i64, value: f64) -> Truth {
    let time = UtcInstant::from(time(hour));
    Truth {
        point: "wis2/0-417-0-38486".to_owned(),
        version: Sha256Digest::of(b"2140"),
        since: None,
        until: time,
        value: Ok(value),
        observed_at: Some(time),
        ready_at: Some(time),
        is_repeat: false,
    }
}

#[test]
fn j26_cold_and_snow_meet_only_in_one_report() {
    let nothing = [None; 2];
    let snow: Option<&'static [u8]> = Some(&[71, 73, 75]);
    let mut reports = vec![
        report(0, snow, nothing),
        report(3, snow, nothing),
        report(6, Some(&[2]), nothing),
        report(9, Some(&[22]), nothing),
        report(12, snow, nothing),
    ];
    let mut truths: Vec<_> = [-1.0, 2.0, -3.0, -3.0, -1.0]
        .iter()
        .zip([0, 3, 6, 9, 12])
        .map(|(&value, hour)| temperature(hour, value))
        .collect();
    let day = window(0, 12);
    let answers = |reports: &[WeatherReport], truths: &[Truth]| {
        let marks = cold_and_wet_marks(day, reports, truths).unwrap();
        let (times, answers): (Vec<_>, Vec<_>) = marks.into_iter().unzip();
        assert_eq!(times, [3, 6, 9, 12].map(time));
        answers
    };
    assert_eq!(answers(&reports, &truths), [NO, NO, NO, YES]);
    // Another time, a second answer and a lost report.
    truths[1].observed_at = Some(UtcInstant::from(time(3)).shifted(60).unwrap());
    truths[2].value = Err(Refusal::Suspect);
    truths.push(temperature(9, -3.0));
    reports.pop();
    assert_eq!(answers(&reports, &truths), [None; 4]);
    for wrong in [window(1, 13), window(0, 4)] {
        assert_eq!(cold_and_wet_marks(wrong, &reports, &truths), None);
    }
}

#[test]
fn j26_gap_or_another_source_does_not_call_a_storm_off() {
    let signal = |source: &'static str, parts: &[Option<bool>]| StormSignal {
        source,
        window: window(0, 18),
        parts: parts.to_vec(),
    };
    let was = signal("icon_global", &[NO, YES, None]);
    let answer = |parts: &[Option<bool>]| is_called_off(&was, &signal("icon_global", parts));
    assert_eq!(answer(&[NO; 3]), YES);
    // It has moved, but is still there.
    assert_eq!(answer(&[NO, NO, YES]), NO);
    assert_eq!(answer(&[None, NO, YES]), NO);
    assert_eq!(answer(&[NO, NO, None]), None);
    assert_eq!(answer(&[None; 3]), None);
    assert_eq!(answer(&[NO; 2]), None);
    assert_eq!(is_called_off(&was, &signal("icon_eu", &[NO; 3])), None);
    let mut shorter = signal("icon_global", &[NO; 3]);
    shorter.window = window(0, 12);
    assert_eq!(is_called_off(&was, &shorter), None);
    // The part of the window has lost it all the same.
    let part = |of: Option<bool>| StormSignal {
        source: "icon_global",
        window: window(6, 12),
        parts: vec![of],
    };
    assert_eq!(is_called_off(&part(YES), &part(NO)), YES);
    // Nothing was there to be taken back, or nobody knows.
    let quiet = signal("icon_global", &[NO; 3]);
    assert_eq!(is_called_off(&quiet, &quiet), NO);
    let unknown = signal("icon_global", &[NO, None, NO]);
    assert_eq!(is_called_off(&unknown, &quiet), None);
}

fn outing() -> Outing {
    let cutoff = "2026-11-10T12:00:00Z".parse().unwrap();
    let members = usize::from(MEMBERS);
    Outing {
        window: Window::after(cutoff, BISHKEK, 1, 6, 12).unwrap(),
        temperature: Ok(vec![vec![5.0; 5]; members]),
        gust: Err(Vec::new()),
        water: Ok(vec![vec![0.0; 4]; members]),
    }
}

fn no_history(outing: &Outing) -> Vec<Drift> {
    let moments = outing.window.moments().into_iter();
    let drift = |time| Drift {
        time,
        median: None,
        dates: 7,
    };
    moments.map(drift).collect()
}

#[test]
fn members_have_water_and_cold_at_the_end_of_the_same_block() {
    let mut outing = outing();
    let water = outing.water.as_mut().unwrap();
    for member in &mut water[..4] {
        member[1] = 0.2;
    }
    water[4][1] = 0.199;
    let temperature = outing.temperature.as_mut().unwrap();
    // At the end of the block, exactly 0 °C.
    temperature[0][2] = 0.0;
    // At its start, that is at the end of the block before it.
    temperature[1][1] = -9.0;
    temperature[2][4] = -9.0;
    // At the start of the window, which is not looked at.
    temperature[3][0] = -9.0;
    temperature[4][2] = -9.0;
    let drifts = no_history(&outing);
    let count = |outing: &Outing, drifts: &[Drift], lift| {
        let rain = ColdRain::of(outing, drifts, lift).unwrap();
        let blocks: Vec<_> = rain.blocks.iter().map(|one| one.count()).collect();
        (rain.together.count(), rain.in_the_window.count(), blocks)
    };
    assert_eq!(count(&outing, &drifts, 0.0), (1, 3, vec![0, 1, 0, 0]));
    // The lift stands for a drift that is not known and is not added to a known one.
    assert_eq!(count(&outing, &drifts, 9.607).0, 0);
    let mut known = drifts.clone();
    known[2].median = Some(0.0);
    assert_eq!(count(&outing, &known, 9.607).0, 1);
    known[2].median = Some(-5.0);
    assert_eq!(count(&outing, &known, 9.607).0, 4);

    assert_eq!(ColdRain::of(&outing, &drifts[1..], 0.0), None);
    outing.water = Err(vec![Loss::Absent(3, window(0, 3))]);
    assert_eq!(ColdRain::of(&outing, &drifts, 0.0), None);
}

#[test]
fn votes_of_the_cold_rain_are_out_of_all_members() {
    let mut outing = outing();
    outing.temperature = Ok(vec![vec![-1.0; 5]; usize::from(MEMBERS)]);
    outing.water = Ok(vec![vec![1.0; 4]; usize::from(MEMBERS)]);
    let rain = ColdRain::of(&outing, &no_history(&outing), 0.0).unwrap();
    assert_eq!(Votes::share(rain.together), 1.0);
}

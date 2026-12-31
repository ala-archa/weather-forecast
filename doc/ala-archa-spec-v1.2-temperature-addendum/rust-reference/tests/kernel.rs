use temperature_reference::{calibrate, Estimate, Mode::*, Pair, Reason::*};

const T: i64 = 500_000;
const CUT: i64 = (T - 72) * 3_600_000;
fn pair(age: i64, e: f64) -> Pair {
    Pair {
        valid_hour: T - age,
        ready_at_ms: CUT,
        forecast_c: -4.0 + e,
        observed_c: -4.0,
    }
}
fn ten() -> Vec<Pair> {
    (4..14).map(|d| pair(24 * d, -2.5)).collect()
}
fn hour(p: &[Pair]) -> Estimate {
    calibrate(Hour30d, T, CUT, -8., p)
}
fn check(e: Estimate, reason: temperature_reference::Reason, n: usize, bias: Option<f64>) {
    assert_eq!(
        (e.reason, e.n, e.bias_c, e.temperature_c),
        (reason, n, bias, -8. - bias.unwrap_or(0.))
    );
}

#[test]
fn hourly_endpoints_and_same_hour() {
    let mut p = ten();
    p[9] = pair(33 * 24, -2.5);
    p.extend([
        pair(34 * 24, 100.),
        pair(95, 100.),
        pair(97, 100.),
        pair(-24, 100.),
    ]);
    check(hour(&p), Applied, 10, Some(-2.5));
    p[0] = pair(3 * 24, -2.5);
    check(hour(&p), Insufficient, 9, None);
}
#[test]
fn ready_equal_is_visible_one_ms_later_is_not() {
    let mut p = ten();
    check(hour(&p), Applied, 10, Some(-2.5));
    p[0].ready_at_ms += 1;
    check(hour(&p), Insufficient, 9, None);
    p.push(pair(96, 1.));
    check(hour(&p), Applied, 10, Some(-2.5));
}
#[test]
fn month_has_720_slots_and_never_replaces_hourly() {
    let p: Vec<_> = (95..=816).map(|h| pair(h, 1.)).collect();
    check(calibrate(Month, T, CUT, -8., &p), Applied, 720, Some(1.));
    check(hour(&p), Applied, 30, Some(1.));
    let mut q: Vec<_> = (96..=815)
        .filter(|h| h % 24 != 0)
        .take(239)
        .map(|h| pair(h, 1.))
        .collect();
    check(calibrate(Month, T, CUT, -8., &q), Insufficient, 239, None);
    q.push(pair(815, 1.));
    check(calibrate(Month, T, CUT, -8., &q), Applied, 240, Some(1.));
    check(hour(&q), Insufficient, 0, None);
}
#[test]
fn distinct_days_and_no_double_count() {
    let mut p = ten();
    p[9] = p[0];
    check(hour(&p), Insufficient, 9, None);
    p.push(pair(24 * 14, -2.5));
    check(hour(&p), Applied, 10, Some(-2.5));
}
#[test]
fn conflicting_pairs_even_with_equal_errors() {
    let mut p = ten();
    p.push(Pair {
        forecast_c: -7.5,
        observed_c: -5.,
        ..p[0]
    });
    check(hour(&p), Ambiguous, 10, None);
    p.reverse();
    check(hour(&p), Ambiguous, 10, None);
}
#[test]
fn median_not_rounded_and_resists_extreme_values() {
    let mut p: Vec<_> = (0..10)
        .map(|i| pair((i + 4) * 24, i as f64 + 0.125))
        .collect();
    check(hour(&p), Applied, 10, Some(4.625));
    p.push(pair(24 * 15, 50.));
    p.reverse();
    check(hour(&p), Applied, 11, Some(5.125));
}
#[test]
fn nonfinite_values_fail_closed_only_when_visible() {
    let mut p = ten();
    p.push(pair(24 * 14, f64::NAN));
    check(hour(&p), Invalid, 11, None);
    p[10].ready_at_ms += 1;
    check(hour(&p), Applied, 10, Some(-2.5));
    let e = calibrate(Hour30d, T, CUT, f64::NAN, &p);
    assert!(e.temperature_c.is_nan() && e.bias_c.is_none() && e.reason == Invalid);
}

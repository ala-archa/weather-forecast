use temperature_reference::{calibrate, Mode, Pair};
fn main() {
    let target = 500_000;
    let cutoff_ms = (target - 24) * 3_600_000;
    let pairs: Vec<_> = (4..=13)
        .map(|day| Pair {
            valid_hour: target - day * 24,
            ready_at_ms: cutoff_ms,
            forecast_c: -7.5,
            observed_c: -5.0,
        })
        .collect();
    println!(
        "{:?}",
        calibrate(Mode::Hour30d, target, cutoff_ms, -8.0, &pairs)
    );
}

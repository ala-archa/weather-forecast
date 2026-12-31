//! Контрольные данные архива Previous Runs, только локальный тест. Формат CSV
//! специально ограничен числами, фиксированными ASCII-кодами и пустыми полями.
use std::{collections::VecDeque, fs, path::Path};
use temperature_reference::{calibrate, Mode, Pair, Reason};

const MS: i64 = 3_600_000;
fn csv(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../reference")
            .join(name),
    )
    .expect("missing reference CSV")
}
struct Row {
    t: i64,
    d: i64,
    obs: Option<f64>,
    f: [Option<f64>; 5],
}
fn main() {
    let grid = csv("grid.csv");
    let z: Vec<_> = grid
        .lines()
        .skip(1)
        .map(|s| s.split(',').nth(3).unwrap().parse::<f64>().unwrap())
        .collect();
    assert_eq!(z, [2927., 3249., 3618., 3687., 3618.]);
    let days = csv("days.csv");
    let rows: Vec<Row> = days
        .lines()
        .skip(1)
        .map(|s| {
            let c: Vec<_> = s.split(',').collect();
            assert_eq!(c.len(), 8);
            let get = |i: usize| {
                if c[i].is_empty() {
                    None
                } else {
                    Some(c[i].parse::<f64>().unwrap())
                }
            };
            Row {
                t: c[0].parse().unwrap(),
                d: c[1].parse().unwrap(),
                obs: get(2),
                f: std::array::from_fn(|j| get(j + 3).map(|x| x - 0.0065 * (3370. - z[j]))),
            }
        })
        .collect();
    assert_eq!(rows.len(), 17472 * 3);
    let expected = csv("expected.csv");
    let mut passed = 0;
    for line in expected.lines().skip(1) {
        let c: Vec<_> = line.split(',').collect();
        let num = |i: usize| c[i].parse::<usize>().unwrap();
        let d = c[0].parse::<i64>().unwrap();
        let group: &[usize] = match c[1] {
            "Trio" => &[0, 1, 3],
            "TrioAI" => &[0, 1, 4],
            "AIFS" => &[4],
            _ => panic!("mix"),
        };
        let mode = match c[2] {
            "hour30d" => Some(Mode::Hour30d),
            "month" => Some(Mode::Month),
            "static" => None,
            _ => panic!("mode"),
        };
        let (mut n, mut used, mut cold, mut miss, mut fa) = (0, 0, 0, 0, 0);
        let (mut sae, mut se) = (0., 0.);
        let mut q = VecDeque::<Pair>::new();
        let mut prev = None;
        for r in rows.iter().filter(|v| v.d == d) {
            if let Some(t) = prev {
                assert_eq!(r.t, t + 1)
            }
            prev = Some(r.t);
            while q.front().is_some_and(|p| p.valid_hour < r.t - 815) {
                q.pop_front();
            }
            let Some(y) = r.obs else { continue };
            let Some(sum) = group.iter().map(|&j| r.f[j]).sum::<Option<f64>>() else {
                continue;
            };
            let raw = sum / group.len() as f64;
            // Для оценки оставляем 2026 год и общие часы пяти продуктов. История начинается в 2025.
            if r.t >= 490896 && r.f.iter().all(Option::is_some) {
                let (actual, b) = if let Some(m) = mode {
                    let a = calibrate(m, r.t, (r.t - 24 * d) * MS, raw, q.make_contiguous());
                    assert!(matches!(a.reason, Reason::Applied | Reason::Insufficient));
                    used += usize::from(a.reason == Reason::Applied);
                    assert_eq!(a.reason == Reason::Applied, a.bias_c.is_some());
                    let b = a.bias_c.unwrap_or(0.);
                    assert!(a.temperature_c.is_finite());
                    assert!((a.temperature_c - (raw - b)).abs() <= 1e-12);
                    (a.temperature_c, b)
                } else {
                    (raw, 0.)
                };
                n += 1;
                // Для порога -10 °C сохраняем порядок операций исходного отчёта.
                // Текущая истина нужна только при оценке.
                let pred = y + ((raw - y) - b);
                let err = actual - y;
                sae += err.abs();
                se += err;
                cold += usize::from(y <= -10.);
                miss += usize::from(y <= -10. && pred > -10.);
                fa += usize::from(y > -10. && pred <= -10.);
            }
            // В архиве доступность условная. В работе нужен фактический ready_at пары.
            q.push_back(Pair {
                valid_hour: r.t,
                ready_at_ms: r.t * MS,
                forecast_c: raw,
                observed_c: y,
            });
        }
        let mae = sae / n as f64;
        let bias = se / n as f64;
        println!(
            "D{d} {} {} n={n} used={used} MAE={mae:.6} bias={bias:.6} cold={cold}/{miss}/{fa}",
            c[1], c[2]
        );
        assert_eq!((n, used), (num(3), num(4)));
        for (j, actual) in [(5, mae), (6, bias)] {
            assert!((actual - c[j].parse::<f64>().unwrap()).abs() < 1e-6);
        }
        if !c[7].is_empty() {
            assert_eq!((cold, miss, fa), (num(7), num(8), num(9)));
        }
        passed += 1;
    }
    assert_eq!(passed, 27);
    println!("OK {passed}/27");
}

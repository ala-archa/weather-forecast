//! Fixed unquoted fixture CSVs. No provider data or system clock.
use std::collections::BTreeMap;
use window13::*;
type Row = Vec<&'static str>;
fn index<const K: usize>(
    data: &'static str,
    fields: [usize; K],
    expected: usize,
) -> BTreeMap<[&'static str; K], Row> {
    let mut out = BTreeMap::new();
    for line in data.lines().skip(1) {
        let row: Row = line.split(',').collect();
        let key = fields.map(|i| row[i]);
        assert!(out.insert(key, row).is_none(), "duplicate {key:?}");
    }
    assert_eq!(out.len(), expected);
    out
}
fn num(s: &str) -> f64 {
    s.parse().unwrap()
}
fn check(v: f64, s: &str) {
    assert!((v - num(s)).abs() < 1e-7, "{v} != {s}");
}
fn flag(s: &str) -> bool {
    match s {
        "True" => true,
        "False" => false,
        _ => panic!("bad flag {s}"),
    }
}
fn complete(v: &[&str]) -> bool {
    v.iter().all(|s| !s.is_empty())
}
fn wind(s: &str) -> bool {
    !s.is_empty() && num(s) >= 15.
}
fn cold(s: &str) -> bool {
    !s.is_empty() && num(s) <= -10.
}
fn rain(s: &str) -> bool {
    !s.is_empty() && num(s) > 0.
}
fn alert(p: f64) -> bool {
    signal(p, 0.2).unwrap()
}
fn symbols(mask: u8) -> &'static str {
    ["-", "W", "C", "WC", "R", "WR", "CR", "WCR"][mask as usize]
}
fn part(o: &Row, h: usize) -> u8 {
    let w = o[6 + 6 * h..12 + 6 * h].iter().any(|v| wind(v));
    let c = o[1 + 2 * h..4 + 2 * h].iter().any(|v| cold(v));
    let r = o[18 + 2 * h..20 + 2 * h].iter().any(|v| rain(v));
    w as u8 | (c as u8) << 1 | (r as u8) << 2
}
#[derive(Default, Clone, Copy)]
struct Day {
    full: bool,
    mask: u8,
    risk: [f64; 3],
}
impl Day {
    fn known(self) -> i32 {
        if self.mask != 0 {
            1
        } else if self.full {
            0
        } else {
            -1
        }
    }
}
fn decisions(
    scope: &'static str,
    days: &[Day],
    init: &[&'static str],
    choices: &mut BTreeMap<[&'static str; 2], Row>,
) -> ([usize; 7], [i32; 2]) {
    let mut counts = [0; 7];
    let mut coeff = vec![0i32; days.len()];
    for i in 0..128 {
        let key = [scope, init[i]];
        let line = choices.remove(&key).unwrap();
        let risks = [days[i].risk[0], days[i + 1].risk[1], days[i + 2].risk[2]];
        let j = select(risks, 0.10).unwrap();
        assert_eq!(line[2].parse::<usize>().unwrap(), j + 1, "{key:?}");
        let full = days[i..=i + 2].iter().all(|x| x.full);
        assert_eq!(flag(line[3]), full);
        assert_eq!(line[4].parse::<i32>().unwrap(), days[i].known());
        assert_eq!(line[5].parse::<i32>().unwrap(), days[i + j].known());
        check(risks[0], line[6]);
        check(risks[j], line[7]);
        coeff[i] += 1;
        coeff[i + j] -= 1;
        if scope == "local" && init[i] == "2026-10-23" {
            let fresh = [Some(days[i + 1].risk[0]), Some(days[i + 2].risk[1])];
            assert_eq!(j, 2);
            assert_eq!(reconsider(j, fresh, 0.10), Ok(Review::Compared(2)));
            assert_eq!(reconsider(j, fresh, 0.), Ok(Review::Compared(1)));
        }
        if !full {
            continue;
        }
        let (x, y) = (days[i].mask, days[i + j].mask);
        if scope == "regional" && init[i] == "2026-11-16" {
            assert_eq!((j, x, y), (2, 2, 1));
        }
        for (n, test) in counts.iter_mut().zip([
            true,
            j != 0,
            x != 0,
            y != 0,
            x.count_ones() > 1,
            y.count_ones() > 1,
            y & !x != 0,
        ]) {
            *n += usize::from(test);
        }
    }
    let mut bound = [0, 0];
    for (day, k) in days.iter().zip(coeff) {
        if day.mask != 0 {
            bound[0] += k;
            bound[1] += k;
        } else if !day.full {
            bound[0] += k.min(0);
            bound[1] += k.max(0);
        }
    }
    (counts, bound)
}

#[test]
fn replay_2026() {
    let obs = index(include_str!("../../reference/obs.csv"), [0], 130);
    let fits = index(include_str!("../../reference/rain_fit.csv"), [0], 3);
    let mut members = index(
        include_str!("../../reference/members.csv"),
        [0, 1, 2, 3],
        19890,
    );
    let mut expected = index(
        include_str!("../../reference/probabilities.csv"),
        [0, 1, 2],
        390,
    );
    let mut pairs = index(include_str!("../../reference/pairs.csv"), [2, 4, 3], 303);
    let mut choices = index(include_str!("../../reference/partial.csv"), [0, 1], 256);
    // Independent sequence of all 2026-08-19 .. 2026-12-29 calendar keys, including init.
    let calendar: Vec<String> = [
        (8, 19, 31),
        (9, 1, 30),
        (10, 1, 31),
        (11, 1, 30),
        (12, 1, 29),
    ]
    .into_iter()
    .flat_map(|(m, a, b)| (a..=b).map(move |d| format!("2026-{m:02}-{d:02}")))
    .collect();
    let ids: Vec<String> = (0..N).map(|i| i.to_string()).collect();
    let mut history = vec![[[None; 5]; 3]; obs.len()];
    let mut local = vec![Day::default(); obs.len()];
    let mut region = local.clone();
    let mut inits = vec![];
    let mut hits = [0usize; 8];
    let mut local_table = [[0usize; 4]; 2];
    let mut bs = [0.; 2];
    let mut extra = [0usize; 2];
    let mut comparisons = BTreeMap::new();
    let mut all_different = 0;
    let mut all_cleared = 0;
    let mut complete_transitions = 0;
    let mut different = 0;
    let mut cleared = 0;
    let mut hidden = [0usize; 2];
    let mut local_bounds = [0i32; 2];
    for (i, o) in obs.values().enumerate() {
        assert_eq!(o[0], calendar[i + 3]);
        let w = o[6..18].iter().any(|v| wind(v));
        let c = o[1..6].iter().any(|v| cold(v));
        let r = o[18..22].iter().any(|v| rain(v));
        let wet = complete(&o[18..22]);
        let full = complete(&o[1..18]);
        local[i].full = full;
        local[i].mask = w as u8 | (c as u8) << 1;
        region[i].full = full && wet;
        let mask = local[i].mask | (r as u8) << 2;
        region[i].mask = mask;
        if full && !wet {
            extra[0] += 1;
            extra[1] += usize::from(w || c);
        }
        let mut factors = [0u8; 3];
        let mut am = [0; 3];
        let mut wind_day = [0; 3];
        for j in 0..3 {
            let d = j + 1;
            let label = ["1", "2", "3"][j];
            let init = calendar[i + 3 - d].as_str();
            let key = [o[0], init, label];
            let e = expected.remove(&key).unwrap();
            if d == 1 {
                inits.push(e[1]);
            }
            assert_eq!(flag(e[3]), full);
            assert_eq!(flag(e[4]), full && wet);
            assert_eq!(flag(e[5]), o[0] == "2026-10-05"); // archive marker, NOT T21 warm-up
            for (col, ok, event) in [
                (16, full, w || c),
                (17, full && wet, mask != 0),
                (18, full, w),
                (19, full, c),
                (20, wet, r),
            ] {
                if ok {
                    assert_eq!(num(e[col]), u8::from(event) as f64, "{key:?} column {col}");
                } else {
                    assert!(e[col].is_empty());
                }
            }
            if complete(&o[6..18]) {
                check(
                    o[6..18]
                        .iter()
                        .map(|v| num(v))
                        .fold(f64::NEG_INFINITY, f64::max),
                    e[21],
                );
            } else {
                assert!(e[21].is_empty());
            }
            if complete(&o[1..6]) {
                check(
                    o[1..6].iter().map(|v| num(v)).fold(f64::INFINITY, f64::min),
                    e[22],
                );
            } else {
                assert!(e[22].is_empty());
            }
            let input: Vec<_> = ids
                .iter()
                .enumerate()
                .map(|(id, member)| {
                    let line = members
                        .remove(&[o[0], init, label, member.as_str()])
                        .unwrap();
                    Member {
                        id,
                        t: std::array::from_fn(|k| num(line[4 + k])),
                        gust: std::array::from_fn(|k| num(line[9 + k])),
                        mm: std::array::from_fn(|k| num(line[13 + k]) * 10800.),
                    }
                })
                .collect();
            for h in 0..2 {
                let n = input
                    .iter()
                    .filter(|m| m.gust[2 * h..2 * h + 2].iter().any(|&v| v >= 15.))
                    .count();
                if h == 0 {
                    am[j] = n;
                }
                check(n as f64 / N as f64, e[23 + h]);
                if full {
                    assert_eq!(num(e[25 + h]), (part(o, h) & 1) as f64);
                } else {
                    assert!(e[25 + h].is_empty());
                }
            }
            let end = i.saturating_sub(d);
            let mut delta = [0.; 5];
            for k in 0..5 {
                let errors: Vec<_> = history[end.saturating_sub(21)..end]
                    .iter()
                    .map(|day| day[j][k])
                    .collect();
                delta[k] = bias21(&errors).unwrap().unwrap_or(0.);
            }
            let fit = &fits[&[label]];
            let wc: Vec<_> = input.iter().map(MemberWC::from).collect();
            let only = evaluate_wc(&wc, delta).unwrap();
            let raw = evaluate(&input, [0.; 5], None).unwrap();
            let a = evaluate(&input, delta, None).unwrap();
            let b = evaluate(&input, delta, Some([num(fit[3]), num(fit[4])])).unwrap();
            let sync = input
                .iter()
                .filter(|m| {
                    m.gust
                        .iter()
                        .enumerate()
                        .any(|(n, &g)| g >= 15. && (n..=n + 1).any(|k| m.t[k] + delta[k] <= -10.))
                })
                .count() as f64
                / N as f64;
            assert_eq!(sync, b.wc_same_block, "{key:?}");
            assert_eq!(sync, only.wc_same_block);
            assert_eq!(only.wc_any, b.wc_any);
            assert_eq!(only.wc_both, b.wc_both);
            local[i].risk[j] = only.wc_any;
            region[i].risk[j] = b.any;
            for (val, &s) in [
                raw.wc_any, a.wc_any, b.p_w, raw.p_c, b.p_c, raw.p_r, b.p_r, raw.any, a.any, b.any,
            ]
            .into_iter()
            .zip(&e[6..16])
            {
                check(val, s);
            }
            assert!((b.any + b.two + b.three - b.p_w - b.p_c - b.p_r).abs() < 1e-10);
            assert!(b.three <= b.two + EPS && b.two <= b.any + EPS && b.any <= 1.);
            factors[j] = alert(b.p_w) as u8 | (alert(b.p_c) as u8) << 1 | (alert(b.p_r) as u8) << 2;
            wind_day[j] = (b.p_w * N as f64).round() as usize;
            if d == 1 {
                let diff = i32::from(alert(only.wc_any)) - i32::from(alert(raw.wc_any));
                if w || c {
                    local_bounds[0] += diff;
                    local_bounds[1] += diff;
                } else if !full {
                    local_bounds[0] += diff.min(0);
                    local_bounds[1] += diff.max(0);
                }
                if full {
                    for (k, p) in [raw.wc_any, only.wc_any].into_iter().enumerate() {
                        let event = w || c;
                        local_table[k][2 * usize::from(!alert(p)) + usize::from(!event)] += 1;
                        bs[k] += (p - u8::from(event) as f64).powi(2);
                    }
                }
            }
            if full && wet {
                let y = pairs.remove(&key).unwrap();
                assert_eq!(
                    [y[0], y[1], y[5]],
                    [symbols(part(o, 0)), symbols(part(o, 1)), symbols(mask)]
                );
                assert_eq!(y[6].parse::<u32>().unwrap(), mask.count_ones());
                for (v, &s) in [
                    b.any, b.two, b.three, b.p_w, b.p_c, b.p_r, b.wc_both, b.wr_both, b.cr_both,
                ]
                .into_iter()
                .zip(&y[7..16])
                {
                    check(v, s);
                }
                if d == 1 {
                    let yes = mask != 0;
                    let multi = mask.count_ones() >= 2;
                    for (n, test) in hits.iter_mut().zip([
                        true,
                        yes,
                        yes && alert(b.any),
                        !yes && alert(b.any),
                        multi,
                        multi && factors[0] == mask,
                        multi && alert(b.two),
                        !multi && alert(b.two),
                    ]) {
                        *n += usize::from(test);
                    }
                }
            }
            for k in 0..5 {
                let mean = input.iter().map(|m| m.t[k]).sum::<f64>() / N as f64;
                if !o[k + 1].is_empty() {
                    history[i][j][k] = Some(num(o[k + 1]) - mean);
                }
            }
        }
        // W20 compares every planned pair, independently of ground-truth coverage.
        let risk = region[i].risk;
        for (a, b) in [(3, 2), (3, 1), (2, 1)] {
            let state = change(Some(risk[a - 1]), Some(risk[b - 1]), 0.20);
            assert!(comparisons.insert((o[0], a, b), state).is_none());
        }
        let step = comparisons[&(o[0], 2, 1)];
        let mismatch = usize::from(step != comparisons[&(o[0], 3, 1)]);
        all_different += mismatch;
        all_cleared += usize::from(step == Change::Cleared);
        if o[0] == "2026-10-22" {
            check(risk[1], "0.23469540");
            check(risk[0], "0.14727173");
            assert_eq!(step, Change::Cleared);
            assert_eq!(comparisons[&(o[0], 3, 1)], Change::Quiet);
            assert_eq!(o[6 + 8], ""); // gust8 missing
            assert_eq!(region[i].known(), -1); // no conclusion about the cancellation
        }
        if region[i].full {
            complete_transitions += 3;
            let removed = factors[1] & !factors[0];
            different += mismatch;
            if step == Change::Cleared {
                cleared += 1;
                assert_eq!(mask, 0);
            }
            if step == Change::Held && removed != 0 {
                hidden[0] += 1;
                hidden[1] += usize::from(removed & mask != 0);
            }
            match o[0] {
                "2026-08-29" => assert_eq!(
                    (comparisons[&(o[0], 3, 2)], step, comparisons[&(o[0], 3, 1)]),
                    (Change::Cleared, Change::Quiet, Change::Cleared)
                ),
                "2026-10-25" => assert_eq!((step, removed & mask & 2), (Change::Held, 2)),
                "2026-11-26" => {
                    assert_eq!((am[1], am[0], wind_day[1], wind_day[0]), (11, 7, 21, 34))
                }
                _ => {}
            }
        }
    }
    assert!(members.is_empty() && expected.is_empty() && pairs.is_empty());
    assert_eq!(local_table, [[43, 36, 2, 41], [40, 18, 5, 59]]);
    assert_eq!(local_bounds, [-5, -3]);
    assert_eq!(extra, [21, 18]);
    let bs = bs.map(|x| x / 122.);
    check(bs[0], "0.21388684");
    check(bs[1], "0.11945910");
    assert_eq!((comparisons.len(), all_different, all_cleared), (390, 9, 6));
    assert_eq!(
        (complete_transitions, different, cleared, hidden),
        (303, 8, 5, [8, 1])
    );
    assert_eq!(hits, [101, 35, 35, 40, 8, 5, 5, 7]);
    let (local_counts, local_bound) = decisions("local", &local, &inits, &mut choices);
    assert_eq!(&local_counts[..4], &[105, 29, 40, 35]);
    assert_eq!(local_bound, [6, 6]);
    let (counts, bound) = decisions("regional", &region, &inits, &mut choices);
    assert!(choices.is_empty());
    assert_eq!(bound, [14, 16]);
    assert_eq!(counts, [86, 39, 31, 17, 5, 5, 5]);
    println!("390 windows, hits={hits:?}, choices={counts:?}, bounds={bound:?}");
    println!("local={local_table:?} BS={bs:.8?} bounds={local_bounds:?}");
    println!(
        "all transitions={}, differing={all_different}, cleared={all_cleared}",
        comparisons.len()
    );
    println!(
        "complete transitions={complete_transitions}, differing={different}, cleared={cleared}"
    );
}

use window13::*;
fn dry() -> Vec<Member> {
    (0..51)
        .map(|id| Member {
            id,
            t: [0.; 5],
            gust: [0.; 4],
            mm: [0.; 4],
        })
        .collect()
}
#[test]
fn wet_extremes() {
    for p in [0.0, 0.5, 1.0] {
        assert_eq!(wet_weight(false, 0., p), p);
        assert_eq!(wet_weight(true, 1., p), p);
    }
    for q in [0.1, 0.7] {
        for p in [0.05, 0.9] {
            assert!(
                (q * wet_weight(true, q, p) + (1. - q) * wet_weight(false, q, p) - p).abs() < 1e-12
            );
        }
    }
}
#[test]
fn checks() {
    let mut v = dry();
    assert_eq!(
        evaluate(&v[..50], [0.; 5], None).unwrap_err(),
        Error::Membership
    );
    v[50].id = 2;
    assert_eq!(evaluate(&v, [0.; 5], None).unwrap_err(), Error::Membership);
    v[50].id = 50;
    v[0].mm[1] = -0.01;
    assert_eq!(evaluate(&v, [0.; 5], None).unwrap_err(), Error::Invalid);
    v[0].mm[1] = 0.;
    v[20].t[4] = f64::NAN;
    assert!(evaluate(&v, [0.; 5], None).is_err());
}
#[test]
fn sequence() {
    let mut v = dry();
    v[0].t[4] = -10.;
    v[0].gust[0] = 15.;
    v[0].mm = [0.25; 4];
    v[1].gust[3] = 15.;
    let p = evaluate(&v, [0.; 5], None).unwrap();
    assert_eq!(p.three, 1. / 51.);
    assert_eq!(p.two, 1. / 51.);
    assert_eq!(p.any, 2. / 51.);
    assert_eq!(p.wc_both, 1. / 51.);
    assert_eq!(p.wc_same_block, 0.);
    v.reverse();
    assert_eq!(evaluate(&v, [0.; 5], None).unwrap().three, p.three);
    v[50].gust[3] = 15.;
    assert_eq!(evaluate(&v, [0.; 5], None).unwrap().wc_same_block, 1. / 51.);
}
#[test]
fn small_samples() {
    assert_eq!(bias21(&[Some(10.); 7]).unwrap(), None);
    let mut x = [Some(8.); 8];
    x[..4].fill(Some(2.));
    assert_eq!(bias21(&x).unwrap(), Some(5.));
    assert!(bias21(&[None; 22]).is_err());
}
#[test]
fn decisions() {
    assert_eq!(select([0.3, 0.2, 0.2], 0.1).unwrap(), 1);
    assert_eq!(select([0.3, 0.20001, 0.25], 0.1).unwrap(), 0);
    assert_eq!(select([0.3; 3], 0.).unwrap(), 0);
    assert!(select([0.3, 0.2, f64::NAN], 0.).is_err());
    assert_eq!(change(Some(0.2), Some(0.19), 0.2), Change::Cleared);
    assert_eq!(change(Some(0.2), None, 0.2), Change::Unknown);
    assert_eq!(change(Some(0.3), Some(0.2), 0.2), Change::Held);
}
#[test]
fn independent_local() {
    let mut input = dry();
    input[0].mm[3] = f64::NAN;
    input[2].gust[2] = 15.0;
    let local: Vec<_> = input.iter().map(MemberWC::from).collect();
    assert_eq!(evaluate_wc(&local, [0.; 5]).unwrap().wc_any, 1.0 / 51.0);
    assert_eq!(evaluate(&input, [0.; 5], None).unwrap_err(), Error::Invalid);
}

#[test]
fn all_blocks_and_both_edges() {
    // No shared oracle: one fixed gust and one fixed temperature in member 0.
    for block in 0..4 {
        for edge in 0..5 {
            let mut v = dry();
            v[0].gust[block] = 15.;
            v[0].t[edge] = -10.;
            let expected = if edge == block || edge == block + 1 {
                1. / 51.
            } else {
                0.
            };
            let wc: Vec<_> = v.iter().map(MemberWC::from).collect();
            let region = evaluate(&v, [0.; 5], None).unwrap();
            assert_eq!(region.wc_both, 1. / 51.);
            assert_eq!(region.wc_same_block, expected, "block={block} edge={edge}");
            assert_eq!(evaluate_wc(&wc, [0.; 5]).unwrap().wc_same_block, expected);
        }
    }
    let mut v = dry();
    v[0].gust[0] = 15.;
    v[1].t[0] = -10.;
    let p = evaluate(&v, [0.; 5], None).unwrap();
    assert_eq!(
        (p.p_w, p.p_c, p.wc_both, p.wc_same_block),
        (1. / 51., 1. / 51., 0., 0.)
    );
    v[0].gust[0] -= EPS / 2.;
    v[1].t[0] += EPS / 2.;
    assert_eq!(evaluate(&v, [0.; 5], None).unwrap().any, 0.);
}
#[test]
fn at_cut() {
    for (p, expected) in [
        (0.20_f64, Change::Held),
        (0.20 - 1e-8, Change::Cleared),
        (0.20 + 1e-8, Change::Held),
    ] {
        let a = (p / (1. - p)).ln();
        for wet in [false, true] {
            let mut v = dry();
            if wet {
                for m in &mut v {
                    m.mm = [0.25; 4];
                }
            }
            let result = evaluate(&v, [0.; 5], Some([a, 0.])).unwrap();
            assert_eq!(result.p_r, result.any);
            assert!((result.any - p).abs() < EPS);
            assert_eq!(change(Some(0.21), Some(result.any), 0.20), expected);
        }
    }
    assert_eq!(
        change(Some(0.21), Some(0.19999999999999993), 0.20),
        Change::Held
    );
    assert_eq!(change(Some(0.21), Some(f64::NAN), 0.20), Change::Unknown);
    assert_eq!(
        change(Some(0.21), Some(0.21), 1. + EPS / 2.),
        Change::Unknown
    );
}
#[test]
fn margins_are_distinct() {
    assert_eq!(select([0.4, 0.3, 0.31], 0.1).unwrap(), 1);
    assert_eq!(select([0.4, 0.3, 0.3 - EPS / 2.], 0.1).unwrap(), 1);
    assert!(!move_strict(0.4, 0.3, 0.1).unwrap());
    assert!(move_strict(0.4, 0.3 - 1e-8, 0.1).unwrap());
    assert!(!move_strict(0.4, 0.4, 0.).unwrap());
    assert!(abstain(0.4, 0.2).unwrap());
    assert!(!abstain(0.2 + EPS / 2., 0.2).unwrap());
    assert!(abstain(0.2 + 1e-8, 0.2).unwrap());
    assert!(signal(f64::INFINITY, 0.2).is_err());
}
#[test]
fn review_uses_two_fresh_scores() {
    let fresh = [Some(7. / 51.), Some(10. / 51.)];
    assert_eq!(reconsider(0, fresh, 0.1), Ok(Review::NotApplicable));
    assert_eq!(reconsider(2, fresh, 0.1), Ok(Review::Compared(2)));
    assert_eq!(reconsider(2, fresh, 0.), Ok(Review::Compared(1)));
    assert_eq!(
        reconsider(1, [Some(0.3), Some(0.2)], 0.1),
        Ok(Review::Compared(2))
    );
    assert_eq!(reconsider(2, [Some(0.2); 2], 0.), Ok(Review::Compared(1)));
    for values in [[None, None], [None, Some(0.1)], [Some(0.3), None]] {
        assert_eq!(reconsider(2, values, 0.1), Ok(Review::Unavailable(2)));
    }
    assert!(reconsider(3, fresh, 0.).is_err());
    assert!(reconsider(1, [Some(f64::NAN), None], 0.).is_err());
}
#[test]
fn mixed_calibration_and_thresholds() {
    // 0..51 wet members. Some overlap cold or windy members, others do not.
    for n in 0..=N {
        let mut v = dry();
        for (i, m) in v.iter_mut().enumerate() {
            if i < n {
                m.mm[0] = 1.;
            }
            if i % 3 == 0 {
                m.gust[1] = 15.;
            }
            if i % 4 == 0 {
                m.t[1] = -10.;
            }
        }
        for z in [-1000., -4f64.ln(), 0., 1000.] {
            let expected = 1. / (1. + (-z).exp());
            let r = evaluate(&v, [0.; 5], Some([z, 0.])).unwrap();
            assert!((r.p_r - expected).abs() < EPS);
            assert!(r.three <= r.two + EPS && r.two <= r.any + EPS && r.any <= 1.);
            assert!((r.any + r.two + r.three - r.p_w - r.p_c - r.p_r).abs() < EPS);
            assert_eq!(signal(r.p_r, 0.20), Ok(z >= -4f64.ln()));
        }
    }
}

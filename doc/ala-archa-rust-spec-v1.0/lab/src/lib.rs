//! Small, deterministic reference functions for the specification, not a model.
pub const W: usize = 167;
pub const N: usize = W * W;
pub const BAD: i16 = i16::MIN;
pub const FIELDS: usize = 18;
pub const BLOCK: usize = 262144;
pub fn quant(x: f64, factor: f64) -> i16 {
    let q = (x * factor).round();
    if !q.is_finite() || q.abs() > 32767.0 {
        BAD
    } else {
        q as i16
    }
}
pub fn cell(x: f64, y: f64) -> Option<usize> {
    let a = ((x - 460551.) / 30.).floor();
    let b = ((4709805. - y) / 30.).floor();
    if (0.0..167.).contains(&a) && (0.0..167.).contains(&b) {
        Some(b as usize * W + a as usize)
    } else {
        None
    }
}
pub fn chill(t: f64, ms: f64) -> Option<f64> {
    let v = ms * 3.6;
    if t > 0. || v < 5. || !t.is_finite() || !v.is_finite() {
        return None;
    }
    let w = v.powf(0.16);
    Some(13.12 + 0.6215 * t - 11.37 * w + 0.3965 * t * w)
}
pub fn es(t: f64) -> f64 {
    6.108 * (17.27 * t / (237.3 + t)).exp()
}
pub fn wet(t: f64, rh: f64, p: f64) -> Option<f64> {
    if !(-50.0..=45.0).contains(&t)
        || !(1.0..=100.0).contains(&rh)
        || !(300.0..=1050.0).contains(&p)
    {
        return None;
    }
    let e = es(t) * rh / 100.;
    let (mut lo, mut hi) = (-80., t);
    for _ in 0..40 {
        let w = (lo + hi) / 2.;
        if es(w) - 0.000662 * p * (t - w) > e {
            hi = w
        } else {
            lo = w
        }
    }
    Some((lo + hi) / 2.)
}
// All points must already have passed the vertical and quality checks.
pub fn crossing(zt: &[(f64, f64)], threshold: f64) -> (i16, Option<f64>) {
    if zt.len() < 2
        || !threshold.is_finite()
        || zt.iter().any(|(z, t)| !z.is_finite() || !t.is_finite())
        || zt.windows(2).any(|w| w[0].0 >= w[1].0)
    {
        return (0, None);
    }
    if zt.iter().all(|p| p.1 <= threshold) {
        return (2, None);
    }
    if zt.iter().all(|p| p.1 > threshold) {
        return (3, None);
    }
    let mut v = None;
    for w in zt.windows(2) {
        let ((a, x), (b, y)) = (w[0], w[1]);
        if x <= threshold && y > threshold {
            return (4, None);
        }
        if x > threshold && y <= threshold {
            v = Some(a + (threshold - x) * (b - a) / (y - x))
        }
    }
    (1, v)
}
pub fn precip_split(total: f64, shares: &[f64]) -> Option<Vec<f64>> {
    if !total.is_finite()
        || total < 0.
        || shares.is_empty()
        || shares.iter().any(|v| !v.is_finite() || *v < 0.)
    {
        return None;
    }
    let sum: f64 = shares.iter().sum();
    if !sum.is_finite() {
        return None;
    }
    Some(
        shares
            .iter()
            .map(|v| {
                if sum > 0. {
                    total * (v / sum)
                } else {
                    total / shares.len() as f64
                }
            })
            .collect(),
    )
}
pub fn available(init: i64, first: i64, complete: i64, cut: i64) -> bool {
    init <= first && first <= complete && complete <= cut
}
pub fn window(age_h: i64, n: i64) -> Option<std::ops::Range<i64>> {
    if age_h < 0 || age_h >= n {
        return None;
    }
    Some(age_h..n.min(age_h + 72))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn position() {
        assert_eq!(cell(461316., 4709280.), Some(17 * 167 + 25));
        assert_eq!(cell(460551., 4709805.), Some(0));
        assert_eq!(cell(465561., 4704795.), None);
        assert_eq!(cell(f64::NAN, 0.), None)
    }
    #[test]
    fn bounds() {
        assert_eq!(quant(-0.05, 10.), -1);
        assert_eq!(quant(-32768., 1.), BAD);
        assert_eq!(quant(1e12, 1.), BAD);
        assert_eq!(quant(f64::NAN, 10.), BAD)
    }
    #[test]
    fn windows() {
        assert_eq!(window(12, 84), Some(12..84));
        assert_eq!(window(13, 84), Some(13..84));
        assert_eq!(window(72, 72), None);
        assert_eq!(window(-1, 84), None)
    }
    #[test]
    fn no_future() {
        assert!(!available(0, 6, 11, 10));
        assert!(available(0, 5, 6, 6));
        assert!(!available(0, 5, 4, 8))
    }
    #[test]
    fn no_magic_wet() {
        assert!(wet(0., 100., 640.).unwrap().abs() < 1e-6);
        assert!(wet(3., 40., 630.).unwrap() < 0.);
        assert!(wet(3., 110., 630.).is_none())
    }
    #[test]
    fn levels() {
        assert_eq!(crossing(&[(3000., 4.), (4000., -1.)], 1.), (1, Some(3600.)));
        assert_eq!(crossing(&[(3., -1.), (4., 1.), (5., -2.)], 0.).0, 4);
        assert_eq!(crossing(&[(1., -2.), (2., 0.)], 0.).0, 2);
        assert_eq!(crossing(&[(1., 2.), (2., 1.)], 0.).0, 3);
        assert_eq!(crossing(&[], 0.).0, 0)
    }
    #[test]
    fn water() {
        assert_eq!(precip_split(6., &[1., 0., 2.]).unwrap(), [2., 0., 4.]);
        assert_eq!(precip_split(6., &[0.; 3]).unwrap(), [2.; 3]);
        assert!(precip_split(-4., &[1.]).is_none())
    }
    #[test]
    fn chill_range() {
        assert!(chill(1., 10.).is_none());
        assert!(chill(-4., 1.).is_none());
        assert_eq!(quant(chill(-10., 10.).unwrap(), 1.), -20)
    }
    #[test]
    fn volume() {
        assert_eq!(N * FIELDS * 2, 1_004_004);
        assert_eq!((N * FIELDS * 2).div_ceil(BLOCK), 4)
    }
}

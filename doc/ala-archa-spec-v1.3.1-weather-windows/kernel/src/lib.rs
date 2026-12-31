//! Reference for a single, previously aligned 12 h IFS ENS slice.
//! No clock, IO, as-of selector, fitting, or public output.
pub const N: usize = 51;
/// Only for probabilities, loss differences and ties, never measurement thresholds.
pub const EPS: f64 = 1e-12;

#[derive(Default, Clone, Copy)]
struct Sum {
    total: f64,
    correction: f64,
}
impl Sum {
    fn add(&mut self, value: f64) {
        let y = value - self.correction;
        let t = self.total + y;
        self.correction = (t - self.total) - y;
        self.total = t;
    }
    fn mean(self) -> f64 {
        self.total / N as f64
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Member {
    pub id: usize,
    pub t: [f64; 5],    // °C including both edges
    pub gust: [f64; 4], // native maxima m/s
    pub mm: [f64; 4],   // nonoverlapping water equivalents
}
#[derive(Debug, Clone, Copy, Default)]
pub struct Result12 {
    pub p_w: f64,
    pub p_c: f64,
    pub p_r: f64,
    pub wc_any: f64,
    pub wc_both: f64,
    pub wc_same_block: f64,
    pub wr_both: f64,
    pub cr_both: f64,
    pub any: f64,
    pub two: f64,
    pub three: f64,
}
#[derive(Debug, PartialEq)]
pub enum Error {
    Membership,
    Invalid,
    OutOfRange,
}

/// Weights move only the wet marginal. This does not assign rain to any sub-interval.
pub fn wet_weight(wet: bool, q: f64, p: f64) -> f64 {
    if q == 0.0 || q == 1.0 {
        p
    } else if wet {
        (p / q).min(1.0)
    } else {
        ((p - q) / (1.0 - q)).max(0.0)
    }
}
pub fn evaluate(
    input: &[Member],
    delta: [f64; 5],
    fit: Option<[f64; 2]>,
) -> Result<Result12, Error> {
    if input.len() != N {
        return Err(Error::Membership);
    }
    if delta.iter().any(|x| !x.is_finite()) {
        return Err(Error::Invalid);
    }
    let mut members = [None; N];
    for m in input {
        if m.id >= N || members[m.id].replace(m).is_some() {
            return Err(Error::Membership);
        }
        if m.mm.iter().any(|x| !x.is_finite() || *x < 0.0) {
            return Err(Error::Invalid);
        }
    }
    let mut flags = [(false, false, false, false); N];
    let mut total = Sum::default();
    let mut wet_count = 0;
    for (idx, opt) in members.iter().enumerate() {
        let m = opt.ok_or(Error::Membership)?;
        let (w, c, same) = wc_flags(&MemberWC::from(m), delta)?;
        let mm = m.mm.iter().sum::<f64>();
        total.add(mm);
        let wet = mm >= 1.0;
        wet_count += usize::from(wet);
        flags[idx] = (w, c, wet, same);
    }
    if !total.total.is_finite() {
        return Err(Error::Invalid);
    }
    let q = wet_count as f64 / N as f64;
    let p = match fit {
        None => q,
        Some([a, b]) => {
            let z = a + b * total.mean().ln_1p();
            if !z.is_finite() {
                return Err(Error::Invalid);
            }
            if z < 0. {
                let e = z.exp();
                e / (1. + e)
            } else {
                1.0 / (1.0 + (-z).exp())
            }
        }
    };
    let mut o = Result12::default();
    let (mut marginal, mut wr, mut cr, mut any, mut two, mut three) = (
        Sum::default(),
        Sum::default(),
        Sum::default(),
        Sum::default(),
        Sum::default(),
        Sum::default(),
    );
    for (w, c, r, same) in flags {
        let s = wet_weight(r, q, p);
        let b = |v: bool| if v { 1.0 } else { 0.0 };
        o.p_w += b(w);
        o.p_c += b(c);
        o.wc_any += b(w || c);
        o.wc_both += b(w && c);
        o.wc_same_block += b(same);
        marginal.add(s);
        wr.add(s * b(w));
        cr.add(s * b(c));
        any.add(if w || c { 1.0 } else { s });
        two.add(if w && c {
            1.0
        } else if w || c {
            s
        } else {
            0.0
        });
        three.add(s * b(w && c));
    }
    for x in [
        &mut o.p_w,
        &mut o.p_c,
        &mut o.wc_any,
        &mut o.wc_both,
        &mut o.wc_same_block,
    ] {
        *x /= N as f64
    }
    if (marginal.mean() - p).abs() > EPS {
        return Err(Error::Invalid);
    }
    o.p_r = p;
    o.wr_both = wr.mean();
    o.cr_both = cr.mean();
    o.any = if o.wc_any == 0. { p } else { any.mean() };
    o.two = two.mean();
    o.three = three.mean();
    Ok(o)
}

/// Median of individual daily residuals, already masked for availability.
/// None corresponds to the separately flagged zero correction.
pub fn bias21(errors: &[Option<f64>]) -> Result<Option<f64>, Error> {
    if errors.len() > 21 {
        return Err(Error::OutOfRange);
    }
    let mut v: Vec<_> = errors.iter().flatten().copied().collect();
    if v.iter().any(|x| !x.is_finite()) {
        return Err(Error::Invalid);
    }
    if v.len() < 8 {
        return Ok(None);
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Ok(Some(v[(n - 1) / 2] * 0.5 + v[n / 2] * 0.5))
}

fn validate(values: &[f64]) -> Result<(), Error> {
    if values.iter().all(|x| (0.0..=1.0).contains(x)) {
        Ok(())
    } else {
        Err(Error::OutOfRange)
    }
}
fn inclusive(x: f64, threshold: f64) -> bool {
    x >= threshold - EPS
}
fn strict(x: f64, threshold: f64) -> bool {
    x > threshold + EPS
}

/// W20. Only call on comparable, available scores.
pub fn signal(p: f64, cut: f64) -> Result<bool, Error> {
    validate(&[p, cut])?;
    Ok(inclusive(p, cut))
}
/// W18. Independent of the move margin, after finding the minimum.
pub fn abstain(minimum: f64, limit: f64) -> Result<bool, Error> {
    validate(&[minimum, limit])?;
    Ok(strict(minimum, limit))
}
/// W19. Positive reduction strictly exceeding the margin.
pub fn move_strict(old: f64, new: f64, margin: f64) -> Result<bool, Error> {
    validate(&[old, new, margin])?;
    Ok(strict(old - new, margin))
}

/// Only for a fully forecast, comparable triple. Output 0,1,2 in chronological order.
pub fn select(p: [f64; 3], margin: f64) -> Result<usize, Error> {
    validate(&[p[0], p[1], p[2], margin])?;
    let minimum = p[0].min(p[1]).min(p[2]);
    if !inclusive(p[0] - minimum, margin) {
        return Ok(0);
    }
    p.iter()
        .position(|&v| !strict(v, minimum))
        .ok_or(Error::Invalid)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Review {
    NotApplicable,
    Unavailable(usize),
    Compared(usize),
}
/// W18. Original indices 0=D1, 1=D2, 2=D3. Fresh values are for original D2, D3.
/// A zero margin implements the unconditional review (earliest date on a tie).
pub fn reconsider(previous: usize, fresh: [Option<f64>; 2], margin: f64) -> Result<Review, Error> {
    validate(&[margin])?;
    match previous {
        0 => return Ok(Review::NotApplicable),
        1 | 2 => (),
        _ => return Err(Error::OutOfRange),
    }
    for x in fresh.into_iter().flatten() {
        validate(&[x])?;
    }
    let [Some(a), Some(b)] = fresh else {
        return Ok(Review::Unavailable(previous));
    };
    let best = if strict(a, b) { 2 } else { 1 };
    let gain = [a, b][previous - 1] - a.min(b);
    Ok(Review::Compared(if inclusive(gain, margin) {
        best
    } else {
        previous
    }))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Change {
    Raised,
    Cleared,
    Held,
    Quiet,
    Unknown,
}
pub fn change(old: Option<f64>, new: Option<f64>, cut: f64) -> Change {
    use Change::*;
    match (
        old.and_then(|x| signal(x, cut).ok()),
        new.and_then(|x| signal(x, cut).ok()),
    ) {
        (Some(true), Some(true)) => Held,
        (Some(true), Some(false)) => Cleared,
        (Some(false), Some(true)) => Raised,
        (Some(false), Some(false)) => Quiet,
        _ => Unknown,
    }
}

/// These are all the values the two-factor path can see.
#[derive(Clone, Copy, Debug)]
pub struct MemberWC {
    pub id: usize,
    pub t: [f64; 5],
    pub gust: [f64; 4],
}
impl From<&Member> for MemberWC {
    fn from(m: &Member) -> Self {
        Self {
            id: m.id,
            t: m.t,
            gust: m.gust,
        }
    }
}
#[derive(Debug, Default)]
pub struct Local12 {
    pub p_w: f64,
    pub p_c: f64,
    pub wc_any: f64,
    pub wc_both: f64,
    pub wc_same_block: f64,
}
fn wc_flags(m: &MemberWC, delta: [f64; 5]) -> Result<(bool, bool, bool), Error> {
    if m.gust.iter().any(|x| !x.is_finite() || *x < 0.0) {
        return Err(Error::Invalid);
    }
    let mut cold = [false; 5];
    for j in 0..5 {
        let t = m.t[j] + delta[j];
        if !t.is_finite() {
            return Err(Error::Invalid);
        }
        cold[j] = t <= -10.0;
    }
    let w = m.gust.map(|x| x >= 15.0);
    let same = (0..4).any(|j| w[j] && (cold[j] || cold[j + 1]));
    Ok((w.contains(&true), cold.contains(&true), same))
}
pub fn evaluate_wc(input: &[MemberWC], delta: [f64; 5]) -> Result<Local12, Error> {
    if input.len() != N {
        return Err(Error::Membership);
    }
    let mut seen = [false; N];
    let mut counts = [0usize; 5];
    for m in input {
        if m.id >= N || seen[m.id] {
            return Err(Error::Membership);
        }
        seen[m.id] = true;
        let (w, c, same) = wc_flags(m, delta)?;
        for (k, x) in [w, c, w || c, w && c, same].into_iter().enumerate() {
            counts[k] += usize::from(x)
        }
    }
    let [p_w, p_c, wc_any, wc_both, wc_same_block] = counts.map(|x| x as f64 / N as f64);
    Ok(Local12 {
        p_w,
        p_c,
        wc_any,
        wc_both,
        wc_same_block,
    })
}

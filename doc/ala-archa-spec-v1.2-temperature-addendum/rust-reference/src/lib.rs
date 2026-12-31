//! Эталон двух альтернативных поправок для одной однородной серии.
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
pub struct Pair {
    pub valid_hour: i64,
    pub ready_at_ms: i64,
    pub forecast_c: f64,
    pub observed_c: f64,
}

#[derive(Clone, Copy, Debug)]
pub enum Mode {
    Hour30d,
    Month,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Applied,
    Insufficient,
    Ambiguous,
    Invalid,
}

#[derive(Clone, Copy, Debug)]
pub struct Estimate {
    pub temperature_c: f64,
    pub bias_c: Option<f64>,
    pub n: usize,
    pub reason: Reason,
}

/// Предусловия отбора серии и единицы времени описаны в README.md.
pub fn calibrate(
    mode: Mode,
    target_hour: i64,
    cutoff_ms: i64,
    raw_c: f64,
    pairs: &[Pair],
) -> Estimate {
    let (step, needed) = match mode {
        Mode::Hour30d => (24, 10),
        Mode::Month => (1, 240),
    };
    let mut slots = BTreeMap::new();
    let mut invalid = !raw_c.is_finite();
    let mut ambiguous = false;
    for p in pairs {
        // Сначала отсечение по времени. Даже конфликт из будущего не виден.
        if p.ready_at_ms > cutoff_ms || p.valid_hour > cutoff_ms.div_euclid(3_600_000) {
            continue;
        }
        let age = target_hour.saturating_sub(p.valid_hour);
        if !(96..=815).contains(&age) || age % step != 0 {
            continue;
        }
        invalid |= !(p.forecast_c - p.observed_c).is_finite();
        let values = (p.forecast_c, p.observed_c);
        if let Some(old) = slots.insert(p.valid_hour, values) {
            ambiguous |= old != values;
        }
    }
    let n = slots.len();
    let unchanged = |reason| Estimate {
        temperature_c: raw_c,
        bias_c: None,
        n,
        reason,
    };
    if invalid {
        return unchanged(Reason::Invalid);
    }
    if ambiguous {
        return unchanged(Reason::Ambiguous);
    }
    if n < needed {
        return unchanged(Reason::Insufficient);
    }

    let mut errors: Vec<_> = slots.into_values().map(|(f, y)| f - y).collect();
    errors.sort_unstable_by(f64::total_cmp);
    let bias = errors[(n - 1) / 2].midpoint(errors[n / 2]);
    let temperature_c = raw_c - bias;
    if !temperature_c.is_finite() {
        return unchanged(Reason::Invalid);
    }
    Estimate {
        temperature_c,
        bias_c: Some(bias),
        n,
        reason: Reason::Applied,
    }
}

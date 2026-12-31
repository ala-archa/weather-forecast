use std::sync::Arc;

use crate::domain::{Interval, UtcSecond};

/// A value of one moment. See [`super::Total`] about the origin.
#[derive(Debug, Clone, PartialEq)]
pub struct Moment<O> {
    pub origin: O,
    pub at: UtcSecond,
    pub value: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interpolated {
    pub value: f64,
    /// Moments of the source that it comes from, the same one twice for an exact match.
    pub supports: [UtcSecond; 2],
    /// Share of the later moment.
    pub weight: f64,
}

/// Linear between two neighbouring moments of one run.
///
/// `schedule` holds all the moments that the source gives, in ascending order. A moment
/// that is due but absent leaves a gap: it is neither stepped over nor extrapolated.
pub fn value_at<O: PartialEq>(
    origin: &O,
    at: UtcSecond,
    schedule: &[UtcSecond],
    moments: &[Moment<O>],
) -> Option<Interpolated> {
    let find = |due: UtcSecond| {
        moments
            .iter()
            .find(|moment| moment.origin == *origin && moment.at == due)
            .map(|moment| moment.value)
            .filter(|value| value.is_finite())
    };
    let next = schedule.partition_point(|&due| due < at);
    let after = *schedule.get(next)?;
    if after == at {
        return Some(Interpolated {
            value: find(at)?,
            supports: [at, at],
            weight: 0.0,
        });
    }
    let before = *schedule.get(next.checked_sub(1)?)?;
    let (from, to) = (find(before)?, find(after)?);
    let seconds = |end| Some(Interval::new(before, end).ok()?.duration_s() as f64);
    let weight = seconds(at)? / seconds(after)?;
    Some(Interpolated {
        value: from + weight * (to - from),
        supports: [before, after],
        weight,
    })
}

/// Momentary values of one run at one node. See [`value_at`] about the schedule.
#[derive(Debug, Clone)]
pub struct Series {
    schedule: Arc<[UtcSecond]>,
    moments: Vec<Moment<()>>,
}

impl Series {
    /// Asks for the value of every moment of the schedule.
    pub fn new(schedule: &Arc<[UtcSecond]>, value: impl Fn(UtcSecond) -> Option<f64>) -> Self {
        let moment = |&at: &UtcSecond| {
            let value = value(at)?;
            Some(Moment {
                origin: (),
                at,
                value,
            })
        };
        Self {
            schedule: Arc::clone(schedule),
            moments: schedule.iter().filter_map(moment).collect(),
        }
    }

    pub fn at(&self, time: UtcSecond) -> Option<f64> {
        self.found(time).map(|found| found.value)
    }

    /// Value together with the moments that it comes from.
    pub fn found(&self, time: UtcSecond) -> Option<Interpolated> {
        value_at(&(), time, &self.schedule, &self.moments)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hour(hour: i64) -> UtcSecond {
        let run: UtcSecond = "2026-12-29T00:00:00Z".parse().unwrap();
        run.checked_add(hour * 3600).unwrap()
    }

    fn moments(origin: &'static str, values: &[(i64, f64)]) -> Vec<Moment<&'static str>> {
        let moment = |&(at, value): &(i64, f64)| Moment {
            origin,
            at: hour(at),
            value,
        };
        values.iter().map(moment).collect()
    }

    fn temperature(at: i64, moments: &[Moment<&'static str>]) -> Option<f64> {
        let schedule = [6, 12, 18].map(hour);
        value_at(&"run", hour(at), &schedule, moments).map(|found| found.value)
    }

    #[test]
    fn t07_stays_between_neighbours_of_one_run() {
        let whole = moments("run", &[(6, -2.0), (12, 4.0), (18, 10.0)]);
        assert_eq!(temperature(9, &whole), Some(1.0));
        // Without +12 the value at +18 must not take its place.
        let gap = moments("run", &[(6, -2.0), (18, 10.0)]);
        assert_eq!(temperature(9, &gap), None);
        assert_eq!(temperature(12, &gap), None);
        let mut mixed = gap;
        mixed.extend(moments("another run", &[(12, 4.0)]));
        assert_eq!(temperature(9, &mixed), None);
    }

    #[test]
    fn nothing_is_known_outside_the_schedule() {
        let whole = moments("run", &[(6, -2.0), (12, 4.0), (18, 10.0)]);
        assert_eq!(temperature(18, &whole), Some(10.0));
        assert_eq!(temperature(19, &whole), None);
        assert_eq!(temperature(5, &whole), None);
        assert_eq!(temperature(6, &moments("run", &[(6, f64::NAN)])), None);
    }

    #[test]
    fn supports_are_named_when_the_step_changes() {
        let schedule = [77, 78, 81].map(hour);
        let values = moments("run", &[(77, 1.0), (78, 0.0), (81, 3.0)]);
        let found = value_at(&"run", hour(79), &schedule, &values).unwrap();
        assert_eq!(found.supports, [hour(78), hour(81)]);
        assert!((found.value - 1.0).abs() < 1e-12);
        let exact = value_at(&"run", hour(78), &schedule, &values).unwrap();
        assert_eq!((exact.supports, exact.weight), ([hour(78); 2], 0.0));
    }
}

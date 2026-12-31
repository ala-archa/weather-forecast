//! Whether a changed forecast still warns of what the unchanged one did, also on the days
//! that were not measured whole.

use super::limits::is_signal;

/// One date of a trial. All dates have the same event, place and lead.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlarmDay {
    /// Share of the unchanged forecast. Without it the date is only counted.
    pub control: Option<f64>,
    /// Share of the changed one. When there is none, the control goes out in its place.
    pub candidate: Option<f64>,
    /// Known as soon as it is confirmed. A quiet day has to be measured whole.
    pub event: Option<bool>,
    /// Everything that the event is made of was measured.
    pub is_whole: bool,
}

/// Hits and the other counts of one forecast on the known days.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub hits: usize,
    pub false_alarms: usize,
    pub misses: usize,
    pub quiet: usize,
}

impl Counts {
    fn add(&mut self, is_alarm: bool, is_event: bool) {
        *match (is_alarm, is_event) {
            (true, true) => &mut self.hits,
            (true, false) => &mut self.false_alarms,
            (false, true) => &mut self.misses,
            (false, false) => &mut self.quiet,
        } += 1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detection {
    /// Fewer hits on the known days or whatever the unknown days were.
    Worse,
    /// The unknown days decide, or nothing has happened at all.
    Unsure,
    Kept,
}

/// The control and the candidate on the same dates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Alarms {
    /// Dates with a control.
    pub days: usize,
    pub without_control: usize,
    /// Dates where the control stood in for the candidate.
    pub returned: usize,
    pub whole: usize,
    pub confirmed: usize,
    /// Confirmed on days that were not measured whole.
    pub confirmed_in_part: usize,
    pub unknown: usize,
    pub control: Counts,
    pub candidate: Counts,
    /// Change of the number of the hits with every possible truth of the unknown days,
    /// the least and the largest. This is not an interval of confidence.
    pub change: (i64, i64),
}

impl Alarms {
    /// `cut` is the least share that is an alarm. Nothing when it is not a share.
    pub fn of(days: &[AlarmDay], cut: f64) -> Option<Self> {
        is_signal(cut, cut)?;
        let mut found = Self::default();
        for day in days {
            let alarm = |share: Option<f64>| is_signal(share?, cut);
            let Some(control) = alarm(day.control) else {
                found.without_control += 1;
                continue;
            };
            let candidate = alarm(day.candidate);
            found.returned += usize::from(candidate.is_none());
            let candidate = candidate.unwrap_or(control);
            found.days += 1;
            found.whole += usize::from(day.is_whole);
            let change = i64::from(candidate) - i64::from(control);
            if let Some(is_event) = day.event {
                found.control.add(control, is_event);
                found.candidate.add(candidate, is_event);
                if is_event {
                    found.confirmed += 1;
                    found.confirmed_in_part += usize::from(!day.is_whole);
                    found.change.0 += change;
                    found.change.1 += change;
                }
            } else {
                found.unknown += 1;
                found.change.0 += change.min(0);
                found.change.1 += change.max(0);
            }
        }
        Some(found)
    }

    /// A smaller mean error does not change this answer.
    pub fn detection(&self) -> Detection {
        if self.change.1 < 0 || self.candidate.misses > self.control.misses {
            Detection::Worse
        } else if self.change.0 < 0 || self.confirmed == 0 {
            Detection::Unsure
        } else {
            Detection::Kept
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(control: f64, candidate: f64, event: Option<bool>) -> AlarmDay {
        AlarmDay {
            control: Some(control),
            candidate: Some(candidate),
            event,
            is_whole: event == Some(false),
        }
    }

    fn of(days: &[AlarmDay]) -> Alarms {
        Alarms::of(days, 0.2).unwrap()
    }

    #[test]
    fn j25_cold_of_a_day_in_part_is_a_miss_that_whole_days_do_not_show() {
        // The day of the specification: the alarm falls from 51 members to 4.
        let lost = day(1.0, 4.0 / 51.0, Some(true));
        let whole = AlarmDay {
            is_whole: true,
            ..day(0.9, 0.5, Some(true))
        };
        let found = of(&[whole]);
        assert_eq!((found.change, found.detection()), ((0, 0), Detection::Kept));
        let found = of(&[whole, whole, lost]);
        assert_eq!(
            (found.whole, found.confirmed, found.confirmed_in_part),
            (2, 3, 1)
        );
        assert_eq!((found.control.hits, found.candidate.hits), (3, 2));
        assert_eq!(
            (found.change, found.detection()),
            ((-1, -1), Detection::Worse)
        );
    }

    #[test]
    fn unknown_days_widen_the_bounds_and_quiet_ones_do_not() {
        let kept = day(0.5, 0.5, Some(true));
        let found = of(&[kept, day(0.5, 0.0, None), day(0.5, 0.0, Some(false))]);
        assert_eq!((found.unknown, found.change), (1, (-1, 0)));
        assert_eq!(found.detection(), Detection::Unsure);
        assert_eq!((found.control.false_alarms, found.candidate.quiet), (1, 1));
        let found = of(&[kept, day(0.0, 0.5, None)]);
        assert_eq!((found.change, found.detection()), ((0, 1), Detection::Kept));
        // One more on a known day does not pay for the one that may be lost.
        let found = of(&[
            day(0.0, 0.5, Some(true)),
            day(0.5, 0.0, None),
            day(0.5, 0.0, None),
        ]);
        assert_eq!(
            (found.change, found.detection()),
            ((-1, 1), Detection::Unsure)
        );
        // Nor does the one that may be won pay for the one that is lost.
        let found = of(&[day(0.5, 0.0, Some(true)), day(0.0, 0.5, None)]);
        assert_eq!(
            (found.change, found.detection()),
            ((-1, 0), Detection::Worse)
        );
        assert_eq!(of(&[]).detection(), Detection::Unsure);
    }

    #[test]
    fn control_stands_in_for_an_absent_candidate_only() {
        let absent = |candidate| AlarmDay {
            candidate,
            ..day(0.5, 0.0, Some(true))
        };
        let found = of(&[absent(None), absent(Some(f64::NAN)), absent(Some(1.5))]);
        assert_eq!(
            (found.returned, found.candidate.hits, found.change),
            (3, 3, (0, 0))
        );
        let mut lone = absent(Some(0.5));
        lone.control = None;
        let found = of(&[lone]);
        assert_eq!(
            (found.days, found.without_control, found.confirmed),
            (0, 1, 0)
        );
    }

    #[test]
    fn share_at_the_cut_is_an_alarm() {
        let found = of(&[day(0.2, 0.2 - 1e-9, Some(true))]);
        assert_eq!((found.control.hits, found.candidate.misses), (1, 1));
        assert_eq!(Alarms::of(&[], 1.5), None);
    }
}

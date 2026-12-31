//! Times in which the hut was cut off, for the purpose of a trial. What had come before stays,
//! everything newer waits: measurements as well as their corrections.

use crate::domain::UtcHour;

/// Lengths that are tried, in hours.
pub const OUTAGES_H: [u32; 3] = [6, 48, 168];
/// From the first cutoff that is judged to the first outage.
const START_H: i64 = 24;
/// From one outage to the next besides its whole days: the last hours move the beginning
/// to another part of the day.
const STEP_H: i64 = 72 + 6;
/// Hours of measurements that the hut sends within an hour after an outage.
const QUEUE_H: i64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Outage {
    /// The last cutoff that everything was known at.
    from: UtcHour,
    /// The first cutoff that everything is known at again.
    until: UtcHour,
}

/// Outages of one trial, in the order of time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outages(Vec<Outage>);

impl Outages {
    /// All outages of one length that begin and end within `[from, to]`. The times depend on
    /// nothing else, so they were fixed before the trial.
    pub fn planned(length_h: u32, from: UtcHour, to: UtcHour) -> Self {
        let length = i64::from(length_h);
        let step = length / 24 * 24 + STEP_H;
        let outage = |number: i64| {
            let start = from.checked_add(START_H + number * step).ok()?;
            let queue = (length + QUEUE_H - 1) / QUEUE_H;
            let until = start.checked_add(length + queue).ok()?;
            (until <= to).then_some(Outage { from: start, until })
        };
        Self((0..).map_while(outage).collect())
    }

    /// The cutoff whose knowledge of the hut is there at the given one.
    pub fn known_at(&self, cutoff: UtcHour) -> UtcHour {
        let has = |one: &&Outage| (one.from..one.until).contains(&cutoff);
        let outage = self.0.iter().find(has);
        outage.map_or(cutoff, |one| one.from)
    }

    /// Whether something about the hut may be missing at the cutoff.
    pub fn is_cut_off(&self, cutoff: UtcHour) -> bool {
        self.known_at(cutoff) != cutoff
    }

    pub fn starts(&self) -> impl Iterator<Item = UtcHour> {
        self.0.iter().map(|one| one.from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-12-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    fn planned(length_h: u32, to: i64) -> Outages {
        Outages::planned(length_h, hour(0), hour(to))
    }

    #[test]
    fn t15_outages_begin_in_all_parts_of_the_day() {
        for length_h in OUTAGES_H {
            let starts: Vec<_> = planned(length_h, 24 * 50).starts().collect();
            let first = starts.iter().take(4);
            let parts: Vec<_> = first.map(|one| one.hours_since(hour(0)) % 24).collect();
            assert_eq!(parts, [0, 6, 12, 18], "{length_h}");
        }
        let starts = |length_h| {
            let found = planned(length_h, 24 * 21);
            found
                .starts()
                .map(|one| one.hours_since(hour(0)))
                .collect::<Vec<_>>()
        };
        assert_eq!(starts(6), [24, 102, 180, 258, 336, 414, 492]);
        assert_eq!(starts(48), [24, 150, 276, 402]);
        assert_eq!(starts(168), [24, 270]);
        // One that would not end is not begun.
        assert_eq!(planned(168, 24 + 168 + 6).starts().count(), 0);
        assert_eq!(planned(168, 24 + 168 + 7).starts().count(), 1);
    }

    #[test]
    fn t15_nothing_new_is_known_until_the_queue_is_over() {
        let outages = planned(48, 100);
        let known = |cutoff| outages.known_at(hour(cutoff)).hours_since(hour(0));
        assert_eq!([0, 23, 24, 25].map(known), [0, 23, 24, 24]);
        // The link is back at 72 and two hours are needed for 48 hours.
        assert_eq!([71, 72, 73, 74, 75].map(known), [24, 24, 24, 74, 75]);
        let cut_off = (0..100).filter(|one| outages.is_cut_off(hour(*one)));
        assert_eq!(cut_off.collect::<Vec<_>>(), (25..74).collect::<Vec<_>>());
        assert_eq!(Outages::default().known_at(hour(50)), hour(50));
    }
}

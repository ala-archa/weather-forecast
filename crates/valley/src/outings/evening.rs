//! Everything that is planned for one evening. A forecast without its values and a rule
//! without its scores stay in the plan with the reason.

use ala::config::WindowExperiment;
use ala::core::{
    Chances, Drift, DriftWay, EventLimits, Outing, PastError, Review, Samples, SimpleScores,
    Target, Votes, Window, choose_by_score, choose_date, drifts, is_refused, review,
};
use ala::domain::{Interval, Sha256Digest, Timing, UtcHour, UtcOffset, UtcSecond};
use ala::ingest::{DriftPlace, EnsembleId, IFS_ENSEMBLE, IFS_GRID, Kept, Lost, OutingQuantity};
use ala::store::{Chosen, Fixed, OutingChoice, OutingEntry, OutingForecast, Phase};

use super::NODE;

/// Forecasts as they are really made on the server, never those of the archive. Ends with
/// the name of the experiment: the former one, window-w1, had another place of the cold.
const TRIAL: &str = "window-live-v1/operational/window-w1-hut";
/// The only anemometer near the hut.
pub const WIND_PLACE: DriftPlace = DriftPlace::Adygene;
pub const COLD_PLACE: DriftPlace = DriftPlace::Hut;
const DAYS: [u32; 3] = [1, 2, 3];
/// Of an outing in hours, and of its part: the first hour of the local time, the hours.
/// Every part has events of its own.
const PARTS: [(u32, u32, u32); 5] = [
    (12, 6, 12),
    (12, 6, 6),
    (12, 12, 6),
    (18, 6, 18),
    (18, 18, 6),
];
/// The outings whose dates are compared.
const MAIN_H: u32 = 12;
const NO_HEIGHT: &str = "the height of the model is not known";
const WIND_OR_COLD: &str = "wind_or_cold";
const HOUR_S: i64 = 3600;
/// Outings with the rain of the lower station. They need a calibration that nobody has
/// made for the server.
pub const REGION: &str = "ifs_ens025/wcr21";
const REGION_AREA: &str = "isoc/Adygene+hut+wis2/0-417-0-38486";
const REGION_EVENTS: [&str; 4] = ["mark", "any", "two", "three"];

/// Name of the events by their limits: the gust, the cold with its place and the water. The
/// numbers are the shortest ones that read back the same, so two limits never share a name.
/// The cold is below zero, a limit above it would have a plus.
pub fn events_of(limits: EventLimits) -> String {
    let EventLimits {
        min_gust_ms,
        max_cold_c,
        min_water_mm,
    } = limits;
    let sign = if max_cold_c > 0.0 { "+" } else { "" };
    let cold = max_cold_c.abs();
    format!(
        "w{min_gust_ms}-c{sign}{cold}-{}-{min_water_mm}",
        COLD_PLACE.id()
    )
}

/// Everything in the log that may be put together. Other limits are another trial: nothing
/// goes on from its evenings, and a report of one does not count those of the other.
pub fn trial_of(limits: EventLimits) -> String {
    format!("{TRIAL}/{}", events_of(limits))
}

/// The outings start at a fixed hour of the local time and consist of whole blocks of the
/// ensemble. Where the clock does not let all three of them into the horizon, nothing could
/// be compared.
pub fn check_zone(settings: &WindowExperiment, local: UtcOffset) -> Result<(), String> {
    let anchor = i64::from(settings.anchor_utc_hour) * HOUR_S;
    // The date does not matter, the clocks are never changed.
    let evening = UtcSecond::from_unix(anchor).and_then(UtcHour::try_from);
    let evening = evening.map_err(|error| error.to_string())?;
    let has = |days: u32| {
        Window::after(evening, local, days, settings.start_local_hour, MAIN_H).is_some()
    };
    if DAYS.into_iter().all(has) {
        return Ok(());
    }
    Err(format!(
        "the outings do not fit the time zone: three of them from {:02}:00 by the local clock \
         must be blocks of three hours of UTC within 72 h after {:02}:00 UTC",
        settings.start_local_hour, settings.anchor_utc_hour
    ))
}

pub struct Plan<'a> {
    pub cutoff: UtcHour,
    pub local: UtcOffset,
    pub settings: &'a WindowExperiment,
    pub inputs: Result<&'a Kept, &'a String>,
    pub past: &'a [PastError],
    /// Entries of the evening before.
    pub before: &'a [Fixed],
}

/// Values of a run with everything that it lacks.
struct Known<'a> {
    id: EnsembleId,
    inputs: Sha256Digest,
    /// What the temperature gets on the way to the hut. Without it only the wind is known.
    lift: Option<f64>,
    samples: Samples<EnsembleId>,
    losses: Vec<Lost>,
    past: &'a [PastError],
}

/// Part of an outing on one of the days.
#[derive(Clone, Copy)]
struct Part {
    days: u32,
    outing: Interval,
    hours: Window,
}

struct Event {
    name: &'static str,
    votes: Option<Votes>,
    mean: Option<f64>,
    needs: &'static [OutingQuantity],
}

impl Plan<'_> {
    /// Entries of every candidate, to be fixed together.
    pub fn candidates(&self) -> Vec<Vec<OutingEntry>> {
        let known = self.inputs.map_err(Clone::clone).map(|kept| Known {
            id: kept.inputs.id,
            inputs: kept.id,
            lift: COLD_PLACE.lift(&kept.inputs.surface),
            samples: kept.inputs.samples(),
            losses: kept.inputs.losses(),
            past: self.past,
        });
        let ways = DriftWay::ALL.into_iter();
        let mut all: Vec<_> = ways.map(|way| self.candidate(&known, way)).collect();
        all.push(self.region());
        all
    }

    fn candidate(&self, known: &Result<Known<'_>, String>, way: DriftWay) -> Vec<OutingEntry> {
        let candidate = format!("{IFS_ENSEMBLE}/{}", way.name());
        let mut entries = Vec::new();
        let mut main = Vec::new();
        let limits = self.settings.limits();
        let events = |outing: &Outing| events(outing, limits);
        for part in self.parts() {
            let (events, history, inputs) = match known {
                Ok(known) => {
                    let (outing, history) = known.outing(part, way);
                    (events(&outing), history, Some(known.inputs))
                }
                Err(_) => (events(&nothing(part.hours)), Vec::new(), None),
            };
            for event in &events {
                let share = match (event.votes, known) {
                    (Some(votes), _) => Ok(votes.share()),
                    (None, Ok(known)) => Err(known.reason(part, event.needs)),
                    (None, Err(reason)) => Err(reason.clone()),
                };
                entries.push(OutingEntry::Forecast(OutingForecast {
                    target: target(part, &candidate, &area(event.name), event.name, limits),
                    cutoff: self.cutoff,
                    days: part.days,
                    share,
                    votes: event.votes.map(Votes::count),
                    mean: event.mean,
                    inputs,
                    history: history.clone(),
                }));
            }
            if part.is_main() {
                main.push((part.outing.start(), events));
            }
        }
        entries.extend(self.choices(&candidate, way, &main));
        entries
    }

    fn choices(
        &self,
        candidate: &str,
        way: DriftWay,
        main: &[(UtcSecond, [Event; 5])],
    ) -> Vec<OutingEntry> {
        let Ok(days): Result<&[_; 3], _> = main.try_into() else {
            return Vec::new();
        };
        let starts = days.each_ref().map(|(start, _)| *start);
        let score = |of: &dyn Fn(&Event) -> Option<f64>, name| {
            days.each_ref()
                .map(|(_, events)| of(events.iter().find(|one| one.name == name)?))
        };
        let shares = score(&|one| one.votes.map(Votes::share), WIND_OR_COLD);
        let date = |place: Option<usize>| match place.and_then(|place| starts.get(place)) {
            Some(start) => Chosen::Date(*start),
            None => Chosen::Missing,
        };
        let first = |policy: String, scores: [Option<f64>; 3], chosen| OutingChoice {
            trial: trial_of(self.settings.limits()),
            cutoff: self.cutoff,
            plan: self.cutoff,
            candidate: candidate.to_owned(),
            policy,
            phase: Phase::First,
            parent: None,
            scores: starts.into_iter().zip(scores).collect(),
            chosen,
        };
        let (margin, limit) = (self.settings.move_margin, self.settings.abstain_limit);
        let refused = match is_refused(shares, limit) {
            Some(true) => Chosen::Refused,
            Some(false) => date(choose_date(shares, 0.0)),
            None => Chosen::Missing,
        };
        let mut choices = vec![
            first(by_margin(margin), shares, date(choose_date(shares, margin))),
            first(format!("least_up_to_{limit:.2}"), shares, refused),
        ];
        // The simple rules are for the model as it is.
        if way == DriftWay::Raw {
            let gust = score(&|one| one.mean, "wind");
            let cold = score(&|one| one.mean.map(|mean| -mean), "cold");
            for (policy, scores) in [("least_gust", gust), ("least_cold", cold)] {
                let chosen = date(choose_by_score(scores, 0.0));
                choices.push(first(policy.to_owned(), scores, chosen));
            }
        }
        choices.extend(self.second_evening(candidate, [shares[0], shares[1]], starts));
        choices.into_iter().map(OutingEntry::Choice).collect()
    }

    /// Looks again at the later dates of the evening before, both out of the new run.
    fn second_evening(
        &self,
        candidate: &str,
        fresh: [Option<f64>; 2],
        starts: [UtcSecond; 3],
    ) -> Option<OutingChoice> {
        let margin = self.settings.move_margin;
        let policy = by_margin(margin);
        let trial = trial_of(self.settings.limits());
        let parent = self.before.iter().find_map(|one| match &one.entry {
            OutingEntry::Choice(choice)
                if choice.trial == trial
                    && choice.phase == Phase::First
                    && (choice.candidate.as_str(), &choice.policy) == (candidate, &policy) =>
            {
                Some(choice)
            }
            _ => None,
        })?;
        let Chosen::Date(kept) = parent.chosen else {
            return None;
        };
        let place = parent.scores.iter().position(|(start, _)| *start == kept);
        // The dates of the first evening come one place earlier now.
        let start = |place: usize| starts.get(place.checked_sub(1)?).copied();
        let chosen = match review(place, fresh, margin) {
            Review::NotNeeded => return None,
            Review::Unavailable(place) => Chosen::NotReviewed(start(place)?),
            Review::Compared(place) => Chosen::Date(start(place)?),
        };
        Some(OutingChoice {
            trial,
            cutoff: self.cutoff,
            plan: parent.plan,
            candidate: candidate.to_owned(),
            policy,
            phase: Phase::Review,
            parent: parent.digest().ok(),
            scores: starts.into_iter().zip(fresh).collect(),
            chosen,
        })
    }

    /// Without a calibration the rain is not known. That is not a dry day.
    fn region(&self) -> Vec<OutingEntry> {
        let reason = match &self.settings.region_fit_id {
            None => "no calibration is chosen".to_owned(),
            Some(name) => format!("no_fit: the server has no calibration {name}"),
        };
        let main = self.parts().filter(|part| part.is_main());
        let limits = self.settings.limits();
        let forecast = |(part, name)| {
            OutingEntry::Forecast(OutingForecast {
                target: target(part, REGION, REGION_AREA, name, limits),
                cutoff: self.cutoff,
                days: part.days,
                share: Err(reason.clone()),
                votes: None,
                mean: None,
                inputs: None,
                history: Vec::new(),
            })
        };
        main.flat_map(|part| REGION_EVENTS.map(|name| (part, name)))
            .map(forecast)
            .collect()
    }

    /// Those that end within the horizon.
    fn parts(&self) -> impl Iterator<Item = Part> {
        let start_hour = self.settings.start_local_hour;
        let part = move |days, (whole, from, hours)| {
            Some(Part {
                days,
                outing: Window::after(self.cutoff, self.local, days, start_hour, whole)?.interval(),
                hours: Window::after(self.cutoff, self.local, days, from, hours)?,
            })
        };
        DAYS.into_iter()
            .flat_map(move |days| PARTS.into_iter().filter_map(move |one| part(days, one)))
    }
}

impl Part {
    fn is_main(self) -> bool {
        let is_whole = self.hours.interval() == self.outing;
        is_whole && self.outing.duration_s() == i64::from(MAIN_H) * HOUR_S
    }
}

impl Known<'_> {
    /// The members in the hours of the part with the temperature at the height of the hut,
    /// and what the correction of each moment rests on.
    fn outing(&self, part: Part, way: DriftWay) -> (Outing, Vec<(usize, Option<f64>)>) {
        let mut outing = Outing::new(part.hours, &self.id, &self.samples);
        let Some(lift) = self.lift else {
            outing.temperature = Err(Vec::new());
            return (outing, Vec::new());
        };
        let drifts = drifts(part.hours, part.days, self.past);
        let history = |one: &Drift| (one.dates, one.median);
        let history = match way {
            DriftWay::Raw => Vec::new(),
            DriftWay::T21 | DriftWay::Half21 => drifts.iter().map(history).collect(),
        };
        let changed = outing.with_drift(lift, &drifts, way);
        // The drifts are of the same hours, so it is always there.
        (changed.unwrap_or(nothing(part.hours)), history)
    }

    /// What the needed quantities lack in the hours of the part.
    fn reason(&self, part: Part, needs: &[OutingQuantity]) -> String {
        if self.lift.is_none() && needs.contains(&OutingQuantity::Temperature) {
            return NO_HEIGHT.to_owned();
        }
        let hours = part.hours.interval();
        let is_inside = |timing| match timing {
            Timing::Instant(time) => hours.start() <= time && time <= hours.end(),
            Timing::Over(one, _) => hours.start() <= one.start() && one.end() <= hours.end(),
        };
        let mut lost = self.losses.iter().filter(|one| {
            let support = &one.support;
            support.days == part.days
                && needs.contains(&support.quantity)
                && is_inside(support.target)
        });
        let Some(first) = lost.next() else {
            return "a value is damaged".to_owned();
        };
        let count = lost.count() + 1;
        let (quantity, reason) = (first.support.quantity, &first.reason);
        format!("{count} values are absent, the first is {quantity:?}: {reason:?}")
    }
}

/// Where the event is looked at. The wind and the cold of a common event are those of two
/// places, nobody has met both of them at one.
pub fn area(event: &str) -> String {
    match event {
        "wind" => WIND_PLACE.id(),
        "cold" => COLD_PLACE.id(),
        _ => format!("{}+{}", WIND_PLACE.id(), COLD_PLACE.id()),
    }
}

fn target(part: Part, candidate: &str, area: &str, event: &str, limits: EventLimits) -> Target {
    Target {
        trial: trial_of(limits),
        candidate: candidate.to_owned(),
        area: area.to_owned(),
        // Of the planned node, whatever the run has: it is known without a run too.
        geometry: Sha256Digest::of(format!("{IFS_GRID} {} {}", NODE[0], NODE[1]).as_bytes()),
        window: part.outing,
        part: part.hours.interval(),
        event: format!("{event}/{}", events_of(limits)),
    }
}

fn nothing(hours: Window) -> Outing {
    Outing {
        window: hours,
        temperature: Err(Vec::new()),
        gust: Err(Vec::new()),
        water: Err(Vec::new()),
    }
}

/// The rain of the model is left out: nobody has compared it with the reports.
fn events(outing: &Outing, limits: EventLimits) -> [Event; 5] {
    const BOTH: &[OutingQuantity] = &[OutingQuantity::Gust, OutingQuantity::Temperature];
    let chances = Chances::of(outing, limits);
    let scores = SimpleScores::of(outing);
    let event = |name, votes, needs| Event {
        name,
        votes,
        mean: None,
        needs,
    };
    [
        Event {
            mean: scores.gust,
            ..event("wind", chances.wind, &BOTH[..1])
        },
        Event {
            mean: scores.cold.map(|cold| -cold),
            ..event("cold", chances.cold, &BOTH[1..])
        },
        event(WIND_OR_COLD, chances.wind_or_cold, BOTH),
        event("wind_and_cold", chances.wind_and_cold, BOTH),
        event(
            "wind_and_cold_in_a_block",
            chances.wind_and_cold_in_a_block,
            BOTH,
        ),
    ]
}

fn by_margin(margin: f64) -> String {
    format!("move_by_{margin:.2}")
}

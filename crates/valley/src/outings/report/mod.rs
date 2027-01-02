//! Compares the kept forecasts for whole outings with what was measured afterwards, on
//! demand and apart from the server. Nothing in the state is changed: the result is files
//! in a new directory.
//!
//! What the specification leaves open was decided in `reports/W23.md` before the first result. A
//! conclusion comes only from `ala::core::judge`, and this command never tells it that
//! the period was registered, so here it cannot be in favour of a candidate.

mod changes;
mod choices;
mod facts;
mod losses;
mod scores;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use serde_json::json;

use ala::config::{ConfigError, Loaded, NodeSettings, ValleySettings, WindowEval};
use ala::core::{MAIN_CUT, SampleKind, Target};
use ala::domain::{Interval, Sha256Digest, UtcHour, UtcInstant, UtcOffset, UtcSecond};
use ala::ingest::LOCAL_FACTS_VERSION;
use ala::store::{
    Archive, Basis, Delivery, EventLog, Fixed, IN_TIME_S, NotEligible, OutingChoice, OutingEntry,
    OutingForecast, OutingLog, Phase, Registered, Stations,
};

use self::facts::{Facts, STEPS};
use super::evening::{COLD_PLACE, Plan, REGION, WIND_PLACE, check_zone, trial_of};
use super::{DAY_H, DIRECTORY, check_state};

/// Experiments that the specification names and nobody has made, and what this report cannot tell.
const NOT_RUN: [&str; 3] = [
    "W34: a calibration of the rain in a new period",
    "the region with the rain: the server has no calibration",
    "the frequency of the events in a training period as a control: there is no such period",
];

/// Hours after the end of an outing until its measurements are expected. Before that it
/// is not over, afterwards what is absent is unknown.
const TRUTH_DELAY_H: i64 = 1;

/// First and last evening, both belong to the report, and the cutoff whose knowledge of
/// the measurements and of the deliveries is used.
#[derive(Debug, Clone, Copy)]
struct Period {
    from: UtcHour,
    to: UtcHour,
    as_of: UtcHour,
}

impl Period {
    fn new([from, to, as_of]: [&OsStr; 3], anchor_h: u32) -> Result<Self, Box<dyn Error>> {
        let hour = |text: &OsStr| -> Result<UtcHour, Box<dyn Error>> {
            Ok(text.to_string_lossy().parse()?)
        };
        let one = Self {
            from: hour(from)?,
            to: hour(to)?,
            as_of: hour(as_of)?,
        };
        if one.from > one.to || one.to > one.as_of {
            return Err("the times must follow each other".into());
        }
        let is_evening =
            |time: UtcHour| (time.start().unix() / 3600).rem_euclid(DAY_H) == i64::from(anchor_h);
        if !is_evening(one.from) || !is_evening(one.to) {
            return Err(format!("the evenings are at {anchor_h}:00 UTC").into());
        }
        Ok(one)
    }

    fn evenings(self) -> Result<Vec<UtcHour>, Box<dyn Error>> {
        let days = self.to.hours_since(self.from) / DAY_H;
        let evenings = (0..=days).map(|day| self.from.checked_add(day * DAY_H));
        Ok(evenings.collect::<Result<_, _>>()?)
    }
}

/// Why a planned forecast or choice has nothing to compare.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Absent {
    /// The evening is not complete yet, so it may still come.
    NotReady,
    LeftOut(String),
    /// It was fixed with other settings of the experiment or by another experiment.
    OtherSettings,
    /// The evening is complete without it.
    NotKept,
    Late,
    AfterMeasurement,
    NoRelease,
    /// It was fixed without a number.
    NoShare(String),
}

impl Absent {
    fn code(&self) -> &'static str {
        match self {
            Self::NotReady => "not_ready",
            Self::LeftOut(_) => "left_out",
            Self::OtherSettings => "other_settings",
            Self::NotKept => "missing",
            Self::Late => "late",
            Self::AfterMeasurement => "after_measurement",
            Self::NoRelease => "no_release",
            Self::NoShare(_) => "no_share",
        }
    }

    fn reason(&self) -> &str {
        match self {
            Self::LeftOut(reason) | Self::NoShare(reason) => reason,
            _ => "",
        }
    }
}

struct Evening {
    cutoff: UtcHour,
    state: Result<Basis, Absent>,
    fixed_at: Option<UtcInstant>,
    delivery: Delivery,
}

/// Hours of the local time, the days from the evening and the whole outing they are of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    days: u32,
    outing_h: i64,
    from_h: i64,
    to_h: i64,
}

/// The outings that the conclusion is about, on the first day.
const MAIN: Slot = Slot {
    days: 1,
    outing_h: 12,
    from_h: 6,
    to_h: 18,
};

impl Slot {
    fn of(forecast: &OutingForecast, local: UtcOffset) -> Self {
        let Target { window, part, .. } = &forecast.target;
        let from_h = local.second_of_day(part.start()) / 3600;
        Self {
            days: forecast.days,
            outing_h: window.duration_s() / 3600,
            from_h,
            to_h: from_h + part.duration_s() / 3600,
        }
    }

    fn on(self, days: u32) -> Self {
        Self { days, ..self }
    }

    fn is_whole(self) -> bool {
        self.to_h - self.from_h == self.outing_h
    }

    fn cells(self) -> String {
        format!(
            "{},{},{},{}",
            self.days, self.outing_h, self.from_h, self.to_h
        )
    }
}

const SLOT_NAMES: &str = "days,outing_h,from_h,to_h";

/// One planned forecast.
struct Row {
    forecast: OutingForecast,
    slot: Slot,
    fixed_at: Option<UtcInstant>,
    share: Result<f64, Absent>,
}

impl Row {
    /// Without the version of its definition, that one is the same for all.
    fn event(&self) -> &str {
        event_name(&self.forecast.target)
    }

    fn start(&self) -> UtcHour {
        UtcHour::floor(self.forecast.target.window.start())
    }
}

fn event_name(target: &Target) -> &str {
    let name = target.event.split('/').next();
    name.unwrap_or_default()
}

/// One planned choice among the dates.
struct Decision {
    /// Only its candidate, rule and dates count when it is absent.
    choice: OutingChoice,
    fixed_at: Option<UtcInstant>,
    absent: Option<Absent>,
}

/// Everything that a report is made of.
struct Findings {
    /// Tells the dates and the hours of the day.
    offset: UtcOffset,
    evenings: Vec<Evening>,
    rows: Vec<Row>,
    decisions: Vec<Decision>,
    facts: BTreeMap<(UtcSecond, UtcSecond), Facts>,
    events: Vec<Registered>,
}

impl Findings {
    /// Nothing when the hours were not over at the time of the report.
    fn facts(&self, hours: Interval) -> Option<&Facts> {
        self.facts.get(&(hours.start(), hours.end()))
    }

    /// Those of Adygene and the hut, the region is never compared.
    fn local(&self) -> impl Iterator<Item = &Row> {
        let rows = self.rows.iter();
        rows.filter(|row| row.forecast.target.candidate != REGION)
    }
}

pub fn report(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    settings: Result<(WindowEval, Sha256Digest), ConfigError>,
    times: [&OsStr; 3],
    dir: &Path,
) -> ExitCode {
    let done = config.map_err(Into::into).and_then(|config| {
        let settings = settings?;
        run(&config, &settings, times, dir)
    });
    match done {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("valley: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    config: &Loaded<ValleySettings>,
    settings: &(WindowEval, Sha256Digest),
    times: [&OsStr; 3],
    dir: &Path,
) -> Result<Vec<String>, Box<dyn Error>> {
    let period = Period::new(times, settings.0.experiment.anchor_utc_hour)?;
    let found = find(config, settings, period)?;
    write(dir, config, settings, period, &found)
}

fn find(
    config: &Loaded<ValleySettings>,
    (settings, digest): &(WindowEval, Sha256Digest),
    period: Period,
) -> Result<Findings, Box<dyn Error>> {
    // The rules of the conclusion are made for this one.
    if (settings.experiment.alert_cut - MAIN_CUT).abs() > f64::EPSILON {
        return Err(format!("the report is only for the limit of {MAIN_CUT}").into());
    }
    let offset = config.project.utc_offset()?;
    check_zone(&settings.experiment, offset)?;
    let root = &config.node.root;
    check_state(root, &["events", "observations", "stations", DIRECTORY])?;
    let as_of = UtcInstant::from(period.as_of.start());
    let events = EventLog::open(root)?;
    let events = events.known_at(as_of, events.last_number()?)?;
    let log = OutingLog::open(&root.join(DIRECTORY))?;
    let link = &config.node.link.url;
    let recipient = link.host_str().unwrap_or_default();

    let mut found = Findings {
        offset,
        evenings: Vec::new(),
        rows: Vec::new(),
        decisions: Vec::new(),
        facts: BTreeMap::new(),
        events,
    };
    let limits = settings.experiment.limits();
    let ours = trial_of(limits);
    let mut planned = Vec::new();
    for cutoff in period.evenings()? {
        let mut entries = log.read(cutoff)?;
        entries.retain(|one| one.frozen_at <= as_of);
        let (state, fixed_at) = state(&entries, &ours, *digest);
        // Those of another trial tell nothing about this one.
        entries.retain(|one| trial(&one.entry) == ours);
        let streams = config.node.streams().into_iter();
        let delivery = streams
            .map(|stream| Delivery::of(cutoff, (stream, recipient), &found.events))
            .max_by_key(certainty)
            .unwrap_or(Delivery::NoRelease);
        found.evenings.push(Evening {
            cutoff,
            state,
            fixed_at,
            delivery,
        });
        planned.push((plan((cutoff, offset), settings), entries));
    }

    let stations = Stations::open(root, config.node.mode)?;
    let hours: BTreeSet<_> = planned
        .iter()
        .flat_map(|(plan, _)| plan)
        .filter_map(|entry| match entry {
            OutingEntry::Forecast(one) => Some(one.target.part),
            _ => None,
        })
        .filter(|part| {
            let end = UtcHour::floor(part.end());
            period.as_of.hours_since(end) >= TRUTH_DELAY_H
        })
        .map(|part| (part.start(), part.end()))
        .collect();
    let archive = Archive::open(root, config.node.state_stream.clone())?;
    found.facts = facts::find(config, (&stations, &archive), limits, period.as_of, &hours)?;

    for (number, (plan, entries)) in planned.into_iter().enumerate() {
        let state = found.evenings.get(number).map(|one| &one.state);
        let state = state.and_then(|state| state.as_ref().err()).cloned();
        for entry in plan {
            let kept = entries.iter().find(|one| is_same(&one.entry, &entry));
            let absent = match (&state, kept) {
                (Some(absent), _) => Some(absent.clone()),
                (None, None) => Some(Absent::NotKept),
                (None, Some(kept)) => found.refusal(config, kept),
            };
            let fixed_at = kept.map(|one| one.frozen_at);
            match kept.map_or(entry, |one| one.entry.clone()) {
                OutingEntry::Forecast(forecast) => {
                    let share = forecast.share.clone().map_err(Absent::NoShare);
                    found.rows.push(Row {
                        slot: Slot::of(&forecast, offset),
                        share: absent.map_or(share, Err),
                        fixed_at,
                        forecast,
                    });
                }
                OutingEntry::Choice(choice) => found.decisions.push(Decision {
                    choice,
                    fixed_at,
                    absent,
                }),
                OutingEntry::Evening(_) => {}
            }
        }
        // A review is planned by the choice of the evening before, not by the calendar.
        for kept in &entries {
            let OutingEntry::Choice(choice) = &kept.entry else {
                continue;
            };
            if choice.phase == Phase::Review {
                found.decisions.push(Decision {
                    choice: choice.clone(),
                    fixed_at: Some(kept.frozen_at),
                    absent: state.clone().or_else(|| found.refusal(config, kept)),
                });
            }
        }
    }
    Ok(found)
}

/// How much is known of a delivery. A cutoff has releases of two streams when the server was
/// changed for the earlier one and back.
fn certainty(delivery: &Delivery) -> u8 {
    match delivery {
        Delivery::NoRelease => 0,
        Delivery::Unknown(_) => 1,
        Delivery::Refused(_) => 2,
        Delivery::Confirmed(..) => 3,
    }
}

/// Everything that an evening should have, whether anything has come out of it or not.
fn plan((cutoff, local): (UtcHour, UtcOffset), settings: &WindowEval) -> Vec<OutingEntry> {
    let nothing = String::new();
    let plan = Plan {
        cutoff,
        local,
        settings: &settings.experiment,
        inputs: Err(&nothing),
        past: &[],
        before: &[],
    };
    plan.candidates().into_iter().flatten().collect()
}

fn is_same(kept: &OutingEntry, planned: &OutingEntry) -> bool {
    match (kept, planned) {
        (OutingEntry::Forecast(kept), OutingEntry::Forecast(planned)) => {
            kept.target == planned.target
        }
        (OutingEntry::Choice(kept), OutingEntry::Choice(planned)) => {
            (&kept.candidate, &kept.policy, kept.phase)
                == (&planned.candidate, &planned.policy, planned.phase)
        }
        _ => false,
    }
}

fn trial(entry: &OutingEntry) -> &str {
    match entry {
        OutingEntry::Forecast(one) => &one.target.trial,
        OutingEntry::Choice(one) => &one.trial,
        OutingEntry::Evening(one) => &one.trial,
    }
}

/// Of an evening out of its last entry, with the time of that one.
fn state(
    entries: &[Fixed],
    trial: &str,
    settings: Sha256Digest,
) -> (Result<Basis, Absent>, Option<UtcInstant>) {
    let last = entries.iter().find_map(|one| match &one.entry {
        OutingEntry::Evening(evening) => Some((evening, one.frozen_at)),
        _ => None,
    });
    let Some((evening, fixed_at)) = last else {
        return (Err(Absent::NotReady), None);
    };
    let state = match &evening.basis {
        _ if evening.trial != trial => Err(Absent::OtherSettings),
        Ok(basis) if basis.settings != settings => Err(Absent::OtherSettings),
        Ok(basis) => Ok(basis.clone()),
        Err(reason) => Err(Absent::LeftOut(reason.clone())),
    };
    (state, Some(fixed_at))
}

impl Findings {
    /// Why a kept forecast or choice may not be compared.
    fn refusal(&self, config: &Loaded<ValleySettings>, kept: &Fixed) -> Option<Absent> {
        let parts: Vec<Interval> = match &kept.entry {
            OutingEntry::Forecast(one) => vec![one.target.part],
            OutingEntry::Choice(one) => {
                let hours = one.scores.iter();
                hours
                    .filter_map(|(start, _)| facts::main_hours(*start))
                    .collect()
            }
            OutingEntry::Evening(_) => Vec::new(),
        };
        // Where nothing was measured nothing was ahead of the forecast. Whether the
        // outcome is known is another question.
        let observed = |part: &Interval| {
            let first = self.facts(*part).and_then(|facts| facts.first_seen);
            first.unwrap_or(part.end().into())
        };
        let observed: Vec<_> = parts.iter().map(observed).collect();
        let streams = config.node.streams().into_iter();
        let states = streams.map(|one| kept.eligible(&observed, one, &self.events));
        // A release of either stream shows that the server worked.
        let state = states.reduce(|one, other| one.or(other));
        match state.unwrap_or(Err(NotEligible::NoRelease)) {
            Ok(()) => None,
            Err(NotEligible::Late) => Some(Absent::Late),
            Err(NotEligible::NothingMeasured | NotEligible::AfterMeasurement) => {
                Some(Absent::AfterMeasurement)
            }
            Err(NotEligible::NoRelease) => Some(Absent::NoRelease),
        }
    }
}

/// Writes the report into a new directory and returns the lines for the operator. The
/// manifest comes last: a report without it is not complete.
fn write(
    dir: &Path,
    config: &Loaded<ValleySettings>,
    (settings, digest): &(WindowEval, Sha256Digest),
    period: Period,
    found: &Findings,
) -> Result<Vec<String>, Box<dyn Error>> {
    fs::create_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let save = |name: &str, text: &str| {
        fs::write(dir.join(name), text).map_err(|error| format!("{name}: {error}"))
    };
    // Everything else can be counted again out of these.
    let sources = [
        ("evenings.csv", evenings(found)),
        ("forecasts.csv", forecasts(found)),
        ("facts.csv", facts::table(&found.facts)),
        ("choices.csv", choices::rows(found)),
    ];
    let hashes: BTreeMap<_, _> = sources
        .iter()
        .map(|(name, text)| (*name, Sha256Digest::of(text.as_bytes())))
        .collect();
    let mut manifest = json!({
        "format": "ala-outings-1",
        "trial": trial_of(settings.experiment.limits()),
        "availability_mode": "operational",
        "experiment_id": settings.experiment_id,
        "settings_sha256": digest,
        "project_sha256": config.project_digest,
        "valley_sha256": config.node_digest,
        "program": env!("CARGO_PKG_VERSION"),
        "mode": config.node.mode.to_string(),
        "first_evening": period.from,
        "last_evening": period.to,
        "eval_as_of": period.as_of,
        "facts": LOCAL_FACTS_VERSION,
        "places": { "wind": WIND_PLACE.id(), "cold": COLD_PLACE.id() },
        "min_gust_ms": settings.experiment.min_gust_ms,
        "max_cold_c": settings.experiment.max_cold_c,
        "min_water_mm": settings.experiment.min_water_mm,
        "in_time_s": IN_TIME_S,
        "cut": MAIN_CUT,
        "main_sample": SampleKind::Service.name(),
        "control": scores::CONTROL,
        "is_registered": false,
        "not_run": NOT_RUN,
        "sources_sha256": hashes,
    });
    let run_id = Sha256Digest::of(manifest.to_string().as_bytes()).to_string();
    let run_id = run_id.get(..16).unwrap_or_default();
    manifest["run_id"] = json!(run_id);
    // Not a part of the name: the same numbers from another build are the same report.
    let program = fs::read("/proc/self/exe").map_err(|error| format!("this program: {error}"))?;
    manifest["program_sha256"] = json!(Sha256Digest::of(&program));
    let verdicts = scores::verdicts(found);
    let conclusions = verdicts.iter().map(|(name, one)| {
        let told = |found: Vec<(&str, String)>| {
            let lines = found.iter().map(|(part, text)| format!("{part}: {text}"));
            lines.collect::<Vec<_>>()
        };
        let shortages = one.shortages().iter();
        let violations = one.violations().iter();
        let contents = json!({
            "conclusion": one.conclusion().name(),
            "shortages": told(shortages.map(|(part, one)| (*part, one.to_string())).collect()),
            "violations": told(violations.map(|(part, one)| (*part, one.to_string())).collect()),
            "blocks_of_5_days": one.blocks(),
            "delta_interval_95": one.interval().map(|(low, high)| [low, high]),
        });
        (name.clone(), contents)
    });
    manifest["verdicts"] = json!(conclusions.collect::<BTreeMap<_, _>>());

    for (name, text) in &sources {
        save(name, text)?;
    }
    let tables = [
        ("coverage.csv", scores::coverage(found)),
        ("delays.csv", scores::delays(found)),
        ("scores.csv", scores::scores(found)),
        ("signals.csv", scores::signals(found)),
        ("bins.csv", scores::bins_table(found)),
        ("losses.csv", losses::losses(found)),
        ("episodes.csv", losses::episodes(found)),
        ("factors.csv", losses::factors(found)),
        ("onsets.csv", losses::onsets(found)),
        ("policies.csv", choices::policies(found)),
        ("reviews.csv", choices::reviews(found)),
        ("returns.csv", choices::returns(found)),
        ("transitions.csv", changes::transitions_table(found)),
        ("revisions.csv", changes::revisions(found)),
        ("gaps.csv", changes::gaps(found)),
        ("hut.csv", changes::hut(config, period, found)?),
    ];
    for (name, text) in &tables {
        save(name, &with_run(run_id, text))?;
    }
    let text = serde_json::to_string_pretty(&manifest)? + "\n";
    save("manifest.json", &text)?;

    let mut lines = vec![format!(
        "report {run_id} of {} evenings",
        found.evenings.len()
    )];
    for (name, verdict) in &verdicts {
        lines.push(format!(
            "{name}: {}, {} shortages, {} violations",
            verdict.conclusion().name(),
            verdict.shortages().len(),
            verdict.violations().len()
        ));
    }
    Ok(lines)
}

/// Puts the name of the report before every line.
fn with_run(run_id: &str, table: &str) -> String {
    let mut text = String::new();
    for (number, line) in table.lines().enumerate() {
        let name = if number == 0 { "run_id" } else { run_id };
        let _ = writeln!(text, "{name},{line}");
    }
    text
}

fn cell(value: Option<impl ToString>) -> String {
    value.map_or_else(String::new, |value| value.to_string())
}

fn number(value: Option<f64>) -> String {
    value.map_or_else(String::new, |value| format!("{value:.8}"))
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

fn outcome(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

/// By the local date.
fn dates(times: &[UtcHour], local: UtcOffset) -> String {
    let date = |time: &UtcHour| local.date(time.start());
    times.iter().map(date).collect::<Vec<_>>().join(" ")
}

fn evenings(found: &Findings) -> String {
    let mut text = "cutoff,state,reason,snapshot,settings,program,run,fixed_at,release,\
                    release_seq,confirmed_at\n"
        .to_owned();
    for one in &found.evenings {
        let basis = one.state.as_ref().ok();
        let absent = one.state.as_ref().err();
        let (release, seq, confirmed_at) = match one.delivery {
            Delivery::NoRelease => ("no_release", None, None),
            Delivery::Unknown(seq) => ("unknown", Some(seq), None),
            Delivery::Refused(seq) => ("refused", Some(seq), None),
            Delivery::Confirmed(seq, at) => ("confirmed", Some(seq), Some(at)),
        };
        let _ = writeln!(
            text,
            "{},{},{},{},{},{},{},{},{release},{},{}",
            one.cutoff,
            absent.map_or("ok", Absent::code),
            quoted(absent.map_or("", Absent::reason)),
            cell(basis.map(|basis| basis.snapshot)),
            cell(basis.map(|basis| basis.settings)),
            cell(basis.map(|basis| &basis.program)),
            cell(basis.map(|basis| basis.run)),
            cell(one.fixed_at),
            cell(seq),
            cell(confirmed_at),
        );
    }
    text
}

fn forecasts(found: &Findings) -> String {
    let mut text = format!(
        "candidate,area,event,cutoff,{SLOT_NAMES},window_start,part_start,part_end,share,code,\
         reason,votes,mean,fixed_at,inputs,moments,moments_without_history,truth_{},full_{},\
         truth_{},full_{}\n",
        STEPS[0].1, STEPS[0].1, STEPS[1].1, STEPS[1].1
    );
    for row in &found.rows {
        let OutingForecast { target, .. } = &row.forecast;
        let absent = row.share.as_ref().err();
        let is_local = target.candidate != REGION;
        let facts = found.facts(target.part).filter(|_| is_local);
        let truths = STEPS.map(|(step, _)| match facts {
            Some(facts) => {
                let (truth, is_full) = facts.about(row.event(), step);
                format!("{},{is_full}", outcome(truth))
            }
            None if is_local => "not_over,".to_owned(),
            None => "not_run,".to_owned(),
        });
        let _ = writeln!(
            text,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            target.candidate,
            target.area,
            target.event,
            row.forecast.cutoff,
            row.slot.cells(),
            target.window.start(),
            target.part.start(),
            target.part.end(),
            cell(row.share.as_ref().ok()),
            absent.map_or("ok", Absent::code),
            quoted(absent.map_or("", Absent::reason)),
            cell(row.forecast.votes),
            cell(row.forecast.mean),
            cell(row.fixed_at),
            cell(row.forecast.inputs),
            row.forecast.history.len(),
            short_moments(row),
            truths.join(","),
        );
    }
    text
}

/// Moments whose temperature was left as it is, because the history is too short.
fn short_moments(row: &Row) -> usize {
    let history = row.forecast.history.iter();
    history.filter(|(_, median)| median.is_none()).count()
}

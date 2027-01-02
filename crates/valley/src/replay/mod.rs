//! Compares forecasts of the hut with what was measured afterwards, on demand and apart
//! from the server. Nothing here goes back into the forecasts: the result is files in a
//! new directory.
//!
//! Real forecasts are taken from their journal, the second calculation only tells whether
//! the inputs still give the same. Forecasts with assumed arrivals of the models are
//! calculated here, never kept in the journal and never put together with the real ones.

mod cold;
mod corrections;
mod output;
mod stations;
#[cfg(test)]
pub(crate) mod tests;
mod vertical;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use serde_json::Value;

use ala::config::{Algorithm, ConfigError, Loaded, ValleySettings, ValleySources};
use ala::domain::{
    Seq, Sha256Digest, SourceId, StreamId, UtcHour, UtcInstant, UtcOffset, UtcSecond,
};
use ala::ingest::{
    AIFS, Arrivals, ControlPoint, LabelError, Truth, is_strict, label_window, temperatures,
};
use ala::store::{
    Archive, Catalog, Event, EventLog, ForecastLog, Frozen, FrozenHour, KnownSeries, SnapshotStore,
    is_in_time,
};

use crate::hut::{self, Calculated, Composition};

pub use self::stations::hut as hut_series;

/// Minutes from the start of a run until all of it is loaded and read: the time of the
/// first request of `sources.yaml` and an hour for the loading. It is an assumption.
const ASSUMED_DELAYS_MIN: [(&str, i64); 6] = [
    ("gfs025", 215 + 60),
    ("icon13", 155 + 60),
    ("ifs025", 360 + 60),
    ("ifs_o1280", 335 + 60),
    ("gefs025", 240 + 60),
    ("ifs_ens025", 425 + 60),
];

/// Of AIFS, only when it is loaded: otherwise it takes no part in any forecast.
const ASSUMED_DELAY_OF_AIFS_MIN: (&str, i64) = (AIFS.source, 295 + 60);

/// All assumed arrivals once more so much later: a result that depends on such a delay
/// is not to be relied upon.
const LATER_S: i64 = 2 * 3600;

/// Where the times of the forecasts and of their inputs come from. It has nothing to do
/// with the mode of delivery and that of the temperature evaluation.
#[derive(Debug, Clone, PartialEq)]
enum Availability {
    Operational,
    Simulated {
        delays_s: BTreeMap<SourceId, i64>,
        /// Already a part of the delays.
        later_s: i64,
    },
}

impl Availability {
    fn name(&self) -> &'static str {
        match self {
            Self::Operational => "operational",
            Self::Simulated { .. } => "simulated_available",
        }
    }
}

/// Cutoffs of the forecasts, both ends belong to it, and the cutoff whose knowledge of
/// the measurements is used.
#[derive(Debug, Clone, Copy)]
struct Span {
    from: UtcHour,
    to: UtcHour,
    as_of: UtcHour,
}

impl Span {
    fn new(from: &OsStr, to: &OsStr, as_of: &OsStr) -> Result<Self, Box<dyn Error>> {
        let hour = |text: &OsStr| -> Result<UtcHour, Box<dyn Error>> {
            Ok(text.to_string_lossy().parse()?)
        };
        let span = Self {
            from: hour(from)?,
            to: hour(to)?,
            as_of: hour(as_of)?,
        };
        if span.from > span.to || span.to > span.as_of {
            return Err("the times must follow each other".into());
        }
        Ok(span)
    }

    fn cutoffs(self) -> Result<Vec<UtcHour>, Box<dyn Error>> {
        let count = u32::try_from(self.to.hours_since(self.from))? + 1;
        Ok(self.from.range(count)?.collect())
    }
}

/// Whether the inputs of the cutoff still give the forecast of the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reproduced {
    Same,
    /// The catalog or the settings are not the same.
    OtherInputs,
    /// The calculation itself is not the same.
    OtherResult,
    Failed,
}

/// Forecast of one variant for one cutoff.
struct Forecast {
    variant: String,
    cutoff: UtcHour,
    /// Absent with assumed arrivals.
    snapshot: Option<Sha256Digest>,
    /// Why it may not be compared at any hour.
    refusal: Option<&'static str>,
    /// With assumed arrivals it is the cutoff itself.
    frozen_at: UtcInstant,
    details: Value,
    hours: Vec<FrozenHour>,
    sha256: Sha256Digest,
    reproduced: Option<Reproduced>,
}

/// One planned value with what is known about it.
#[derive(Debug, Clone, PartialEq)]
struct Pair {
    method: String,
    cutoff: UtcHour,
    /// Number of the frame.
    frame: u32,
    target: UtcHour,
    /// Of the only model run, a blend has several.
    run: Option<UtcSecond>,
    forecast: Result<f64, &'static str>,
    /// Whether a correction was applied, absent for the methods that have none.
    is_corrected: Option<bool>,
    /// What has become of the correction.
    correction: Option<String>,
    frozen_at: Option<UtcInstant>,
    truth: Result<f64, String>,
    observed_at: Option<UtcInstant>,
    /// When both the forecast and the measurement were known.
    ready_at: Option<UtcInstant>,
    /// Whether the hour passes the narrow mask too, absent while that is not known.
    is_strict: Option<bool>,
}

/// What the server did with a cutoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    Closed,
    Missed,
}

/// A release and what the hut has answered.
#[derive(Debug, Default)]
struct Delivery {
    /// Absent in the journals of the versions that did not write it.
    cutoff: Option<UtcHour>,
    released_at: Option<UtcInstant>,
    /// The first of the nodes.
    confirmed_at: Option<UtcInstant>,
    refused_at: Option<UtcInstant>,
}

#[derive(Debug, Default)]
struct Journal {
    works: BTreeMap<UtcHour, Work>,
    /// By the stream and the number.
    deliveries: BTreeMap<(String, Seq), Delivery>,
}

impl Journal {
    fn delivery(&mut self, stream: &StreamId, seq: Seq) -> &mut Delivery {
        self.deliveries
            .entry((stream.to_string(), seq))
            .or_default()
    }
}

/// The truth of an hour and whether it passes the narrow mask.
type Known = (Truth, Option<bool>);

/// Everything that a report is made of.
struct Findings {
    /// Tells the dates and the hours of the day.
    local: UtcOffset,
    /// In the order of the report, the control first.
    methods: Vec<String>,
    /// Those of the journal, the control first.
    variants: Vec<String>,
    cutoffs: Vec<UtcHour>,
    forecasts: Vec<Forecast>,
    /// Empty with assumed arrivals: they never happened.
    journal: Journal,
    pairs: Vec<Pair>,
}

pub fn replay(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    kind: &OsStr,
    [from, to, as_of]: [&OsStr; 3],
    dir: &Path,
) -> ExitCode {
    let done = config.map_err(Into::into).and_then(|config| {
        let span = Span::new(from, to, as_of)?;
        run(&config, kind, span, dir)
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
    kind: &OsStr,
    span: Span,
    dir: &Path,
) -> Result<Vec<String>, Box<dyn Error>> {
    let is_real = match kind.to_str() {
        Some("operational") => true,
        Some("simulated") => false,
        _ => return Err("the replay is either operational or simulated".into()),
    };
    // The stores create themselves, a mistake in the path must not leave empty ones.
    if !config.node.root.is_dir() {
        return Err(format!("{}: there is no state", config.node.root.display()).into());
    }
    let report = |availability: &Availability, dir: &Path| {
        let found = find(config, availability, span)?;
        output::write(dir, config, availability, span, &found)
    };
    if is_real {
        return report(&Availability::Operational, dir);
    }
    let mut lines = Vec::new();
    for (name, later_s) in [("as-assumed", 0), ("2h-later", LATER_S)] {
        let availability = Availability::Simulated {
            delays_s: assumed_delays(&config.node.sources, later_s)?,
            later_s,
        };
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        lines.extend(report(&availability, &dir.join(name))?);
    }
    Ok(lines)
}

fn assumed_delays(
    sources: &ValleySources,
    later_s: i64,
) -> Result<BTreeMap<SourceId, i64>, Box<dyn Error>> {
    let delays = ASSUMED_DELAYS_MIN.iter();
    let of_aifs = sources.aifs025.then_some(&ASSUMED_DELAY_OF_AIFS_MIN);
    delays
        .chain(of_aifs)
        .map(|(source, minutes)| Ok((source.parse()?, minutes * 60 + later_s)))
        .collect()
}

fn find(
    config: &Loaded<ValleySettings>,
    availability: &Availability,
    span: Span,
) -> Result<Findings, Box<dyn Error>> {
    let (root, mode) = (&config.node.root, config.node.mode);
    let store = SnapshotStore::open(root, mode)?;
    let catalog = Catalog::open(root, mode)?;
    let models = (&store, &catalog);
    let (forecasts, journal) = match availability {
        Availability::Operational => (kept(config, models, span)?, journal(config, span)?),
        Availability::Simulated { delays_s, .. } => {
            let forecasts = assumed(config, models, span, delays_s)?;
            (forecasts, Journal::default())
        }
    };
    let truths = truths(config, span)?;
    let families = config.project.forecast.primary_families.iter();
    // The voices are kept in the order of the families.
    let families: Vec<(String, usize)> = families
        .map(|one| {
            let name = serde_json::from_value(serde_json::to_value(one)?)?;
            Ok((name, *one as usize))
        })
        .collect::<Result<_, serde_json::Error>>()?;
    let control = Algorithm::Baseline1.id();
    let others: BTreeSet<&str> = forecasts.iter().map(|one| one.variant.as_str()).collect();
    let others: Vec<&str> = others.into_iter().filter(|one| *one != control).collect();

    let by_key: BTreeMap<_, _> = forecasts
        .iter()
        .map(|one| ((one.variant.as_str(), one.cutoff), one))
        .collect();
    let mut pairs = Vec::new();
    let mut add = |method: &str, variant: &str, family: Option<usize>| {
        for cutoff in span.cutoffs()? {
            let forecast = by_key.get(&(variant, cutoff)).copied();
            let forecast = forecast.ok_or(match journal.works.get(&cutoff) {
                Some(Work::Missed) => "server_stopped",
                _ => "no_forecast",
            });
            pairs.extend(pairs_of(
                config,
                (method, family),
                cutoff,
                forecast,
                &truths,
            )?);
        }
        Ok::<_, Box<dyn Error>>(())
    };
    add(control, control, None)?;
    // The voices of the blend are forecasts too, as they were on the way to it.
    for (family, number) in &families {
        add(family, control, Some(*number))?;
    }
    for other in &others {
        add(other, other, None)?;
    }
    let families = families.into_iter().map(|(name, _)| name);
    let others: Vec<String> = others.into_iter().map(str::to_owned).collect();
    let control = || [control.to_owned()].into_iter();
    Ok(Findings {
        local: config.project.utc_offset()?,
        methods: control().chain(families).chain(others.clone()).collect(),
        variants: control().chain(others).collect(),
        cutoffs: span.cutoffs()?,
        forecasts,
        journal,
        pairs,
    })
}

/// Forecasts of the journal that were there at the time of the report. One that is late
/// for it does not exist yet, otherwise the same report would change.
fn kept(
    config: &Loaded<ValleySettings>,
    models: (&SnapshotStore, &Catalog),
    span: Span,
) -> Result<Vec<Forecast>, Box<dyn Error>> {
    let log = ForecastLog::open(&config.node.root)?;
    let control = Algorithm::Baseline1.id();
    let place = hut::key(&config.project.station, span.from, control.to_owned());
    let mut found = Vec::new();
    for variant in log.variants(&place.site, place.site_version)? {
        for cutoff in span.cutoffs()? {
            let frozen = log.read(&hut::key(&config.project.station, cutoff, variant.clone()))?;
            let Some(frozen) = frozen.filter(|one| one.frozen_at <= span.as_of.start().into())
            else {
                continue;
            };
            let refusal = refusal(models.0, cutoff, &frozen);
            let reproduced = Composition::of_variant(&variant)
                .map(|one| repeat(config, one, models, cutoff, &frozen));
            let Frozen {
                snapshot,
                frozen_at,
                details,
                hours,
            } = frozen;
            found.push(Forecast {
                snapshot: Some(snapshot),
                refusal,
                reproduced,
                ..forecast(&variant, cutoff, frozen_at, Calculated { details, hours })?
            });
        }
    }
    Ok(found)
}

/// Why a forecast may not be compared, whatever the hour is.
fn refusal(store: &SnapshotStore, cutoff: UtcHour, frozen: &Frozen) -> Option<&'static str> {
    // Saving what is there already writes nothing and tells its digest.
    let snapshot = store.load(cutoff).and_then(|one| store.save(&one));
    match snapshot {
        Err(_) => Some("no_snapshot"),
        Ok(snapshot) if snapshot != frozen.snapshot => Some("other_snapshot"),
        Ok(_) => None,
    }
}

/// Events that were known at the time of the report.
fn journal(config: &Loaded<ValleySettings>, span: Span) -> Result<Journal, Box<dyn Error>> {
    let log = EventLog::open(&config.node.root)?;
    let mut found = Journal::default();
    let since = UtcInstant::from(span.from.start());
    for one in log.known_at(span.as_of.start().into(), log.last_number()?)? {
        let at = Some(one.happened_at);
        let is_asked = one.happened_at >= since;
        match one.event {
            Event::Closed { cutoff, .. } => {
                found.works.insert(cutoff, Work::Closed);
            }
            Event::Missed { cutoff } => {
                found.works.insert(cutoff, Work::Missed);
            }
            Event::Released {
                stream,
                seq,
                cutoff,
                ..
            } if is_asked => {
                let one = found.delivery(&stream, seq);
                one.released_at = at;
                one.cutoff = cutoff;
            }
            Event::Confirmed { stream, seq, .. } if is_asked => {
                let one = found.delivery(&stream, seq);
                one.confirmed_at = one.confirmed_at.or(at);
            }
            Event::Refused { stream, seq, .. } if is_asked => {
                let one = found.delivery(&stream, seq);
                one.refused_at = one.refused_at.or(at);
            }
            Event::Released { .. } | Event::Confirmed { .. } | Event::Refused { .. } => {}
        }
    }
    Ok(found)
}

/// Calculates again from what the catalog knew at the cutoff.
fn repeat(
    config: &Loaded<ValleySettings>,
    composition: Composition,
    models: (&SnapshotStore, &Catalog),
    cutoff: UtcHour,
    frozen: &Frozen,
) -> Reproduced {
    let Ok(again) = hut::calculate(config, composition, models, cutoff, Arrivals::Kept) else {
        return Reproduced::Failed;
    };
    if again.details != frozen.details {
        Reproduced::OtherInputs
    } else if again.hours != frozen.hours {
        Reproduced::OtherResult
    } else {
        Reproduced::Same
    }
}

fn assumed(
    config: &Loaded<ValleySettings>,
    models: (&SnapshotStore, &Catalog),
    span: Span,
    delays_s: &BTreeMap<SourceId, i64>,
) -> Result<Vec<Forecast>, Box<dyn Error>> {
    let arrivals = Arrivals::Assumed {
        delays_s,
        as_of: span.as_of,
    };
    let mut found = Vec::new();
    for composition in Composition::kept(&config.node.sources) {
        let variant = composition.variant();
        for cutoff in span.cutoffs()? {
            let calculated = hut::calculate(config, composition, models, cutoff, arrivals)?;
            let frozen_at = cutoff.start().into();
            found.push(forecast(&variant, cutoff, frozen_at, calculated)?);
        }
    }
    Ok(found)
}

fn forecast(
    variant: &str,
    cutoff: UtcHour,
    frozen_at: UtcInstant,
    Calculated { details, hours }: Calculated,
) -> Result<Forecast, Box<dyn Error>> {
    let mut contents = details.clone();
    for hour in &hours {
        let value = match &hour.temperature {
            Ok(value) => value.to_string(),
            Err(reason) => reason.clone(),
        };
        contents += &format!("\n{} {value} {}", hour.start, hour.details);
    }
    Ok(Forecast {
        variant: variant.to_owned(),
        cutoff,
        snapshot: None,
        refusal: None,
        frozen_at,
        details: serde_json::from_str(&details)?,
        hours,
        sha256: Sha256Digest::of(contents.as_bytes()),
        reproduced: None,
    })
}

/// The best knowledge of the temperature at the time of the report, for every hour that a
/// forecast speaks about. There is nothing for the hours that are not over.
fn truths(
    config: &Loaded<ValleySettings>,
    span: Span,
) -> Result<BTreeMap<UtcHour, Known>, Box<dyn Error>> {
    let archive = Archive::open(&config.node.root, config.node.state_stream.clone())?;
    let station = &config.project.station;
    let hut = [ControlPoint::hut(station.location(), station.elevation_m)];
    let last = span.to.checked_add(i64::from(frames(config)) - 1)?;
    let last = last.min(span.as_of);
    let count = u32::try_from(last.hours_since(span.from))? + 1;
    let mut found = BTreeMap::new();
    for hour in span.from.range(count)? {
        let known = archive.known_at(span.as_of, label_window(hour)?)?;
        match temperatures(hour, span.as_of, &hut, &known, &KnownSeries::new()) {
            Ok(truths) => found.extend(truths.into_iter().map(|truth| {
                let strict = truth
                    .observed_at
                    .and_then(|time| is_strict(hour, time, span.as_of, &known));
                (hour, (truth, strict))
            })),
            Err(LabelError::WindowOpen(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(found)
}

fn frames(config: &Loaded<ValleySettings>) -> u32 {
    config.project.clock.publish_hours + config.project.clock.reserve_hours
}

fn pairs_of(
    config: &Loaded<ValleySettings>,
    (method, family): (&str, Option<usize>),
    cutoff: UtcHour,
    forecast: Result<&Forecast, &'static str>,
    truths: &BTreeMap<UtcHour, Known>,
) -> Result<Vec<Pair>, Box<dyn Error>> {
    let mut pairs = Vec::new();
    for (frame, target) in (0..).zip(cutoff.range(frames(config))?) {
        let (truth, is_strict) = match truths.get(&target) {
            Some((truth, is_strict)) => (Some(truth), *is_strict),
            None => (None, None),
        };
        let observed_at = truth.and_then(|truth| truth.observed_at);
        let mut correction = None;
        let (value, run) = match forecast {
            Err(reason) => (Err(reason), None),
            Ok(one) => {
                let hour = one.hours.iter().find(|hour| hour.start == target.start());
                if let (Some(hour), None) = (hour, family) {
                    let details: Value = serde_json::from_str(&hour.details)?;
                    let outcome = details["correction"]["outcome"].as_str();
                    correction = outcome.map(str::to_owned);
                }
                let (value, run) = match family {
                    None => (
                        hour.and_then(|hour| hour.temperature.as_ref().ok().copied()),
                        only_run(&one.details, hour)?,
                    ),
                    Some(number) => voice(&one.details, hour, number)?,
                };
                let value = value.ok_or("no_model").and_then(|value| {
                    timely(cutoff, one.frozen_at, target, observed_at)?;
                    one.refusal.map_or(Ok(value), Err)
                });
                (value, run)
            }
        };
        let frozen_at = forecast.ok().map(|one| one.frozen_at);
        let known_at = truth.and_then(|truth| truth.ready_at);
        pairs.push(Pair {
            method: method.to_owned(),
            cutoff,
            frame,
            target,
            run,
            forecast: value,
            is_corrected: correction.as_ref().map(|outcome| outcome == "applied"),
            correction,
            frozen_at,
            truth: truth.map_or(Err("pending".to_owned()), |truth| {
                truth.value.map_err(|refusal| refusal.to_string())
            }),
            observed_at,
            ready_at: frozen_at.zip(known_at).map(|(one, other)| one.max(other)),
            is_strict,
        });
    }
    Ok(pairs)
}

/// Why the forecast may not be compared as one made ahead of the hour. The current hour is
/// only a diagnosis: it is never ahead, so it is judged as the next one.
fn timely(
    cutoff: UtcHour,
    frozen_at: UtcInstant,
    target: UtcHour,
    observed_at: Option<UtcInstant>,
) -> Result<(), &'static str> {
    let ahead = target.max(cutoff.checked_add(1).unwrap_or(target));
    // The window of a measurement opens long after the limit, so it needs no other check.
    if is_in_time(cutoff, frozen_at, ahead.start()) {
        return Ok(());
    }
    let target_at = UtcInstant::from(target.start());
    let known_from = observed_at.map_or(target_at, |time| time.min(target_at));
    Err(if target > cutoff && frozen_at >= known_from {
        "after_target"
    } else {
        "late"
    })
}

/// Start of the run that a candidate of a single source comes from. A mix has several.
fn only_run(
    details: &Value,
    hour: Option<&FrozenHour>,
) -> Result<Option<UtcSecond>, Box<dyn Error>> {
    let sources = details["sources"].as_array().map(Vec::as_slice);
    let (Some([source]), Some(hour)) = (sources, hour) else {
        return Ok(None);
    };
    let hour: Value = serde_json::from_str(&hour.details)?;
    let run = hour["run"].as_u64().map(usize::try_from).transpose()?;
    let start = run.and_then(|run| source["runs"][run]["run"].as_str());
    Ok(start.map(str::parse).transpose()?)
}

/// Temperature that one family has given to the blend, and the run it comes from.
fn voice(
    details: &Value,
    hour: Option<&FrozenHour>,
    number: usize,
) -> Result<(Option<f64>, Option<UtcSecond>), Box<dyn Error>> {
    let Some(hour) = hour else {
        return Ok((None, None));
    };
    let hour: Value = serde_json::from_str(&hour.details)?;
    let voice = &hour["temperature"]["voices"][number];
    let run = voice["run"].as_u64().map(usize::try_from).transpose()?;
    let start = run.and_then(|run| details["runs"][run]["run"].as_str());
    Ok((
        voice["values"][0].as_f64(),
        start.map(str::parse).transpose()?,
    ))
}

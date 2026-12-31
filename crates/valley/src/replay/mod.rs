//! Compares forecasts of the hut with what was measured afterwards, on demand and apart
//! from the server. Nothing here goes back into the forecasts: the result is files in a
//! new directory.
//!
//! Real forecasts are taken from their journal, the second calculation only tells whether
//! the inputs still give the same. Forecasts with assumed arrivals of the models are
//! calculated here, never kept in the journal and never put together with the real ones.

mod output;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsStr;
use std::path::Path;
use std::process::ExitCode;

use serde_json::Value;

use ala::config::{Algorithm, ConfigError, Loaded, ValleySettings};
use ala::domain::{Sha256Digest, SourceId, UtcHour, UtcInstant, UtcSecond};
use ala::ingest::{Arrivals, ControlPoint, LabelError, Truth, label_window, temperatures};
use ala::store::{Archive, Catalog, ForecastLog, Frozen, FrozenHour, KnownSeries, SnapshotStore};

use crate::hut::{self, Calculated};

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

/// Where the times of the forecasts and of their inputs come from. It has nothing to do
/// with the mode of delivery and that of the temperature evaluation.
#[derive(Debug, Clone, PartialEq)]
enum Availability {
    Operational,
    Simulated { delays_s: BTreeMap<SourceId, i64> },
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
    snapshot: Option<Sha256Digest>,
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
    frozen_at: Option<UtcInstant>,
    truth: Result<f64, String>,
    observed_at: Option<UtcInstant>,
}

/// Everything that a report is made of.
struct Findings {
    /// In the order of the report, the control first.
    methods: Vec<String>,
    forecasts: Vec<Forecast>,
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
    let availability = match kind.to_str() {
        Some("operational") => Availability::Operational,
        Some("simulated") => Availability::Simulated {
            delays_s: assumed_delays()?,
        },
        _ => return Err("the replay is either operational or simulated".into()),
    };
    // The stores create themselves, a mistake in the path must not leave empty ones.
    if !config.node.root.is_dir() {
        return Err(format!("{}: there is no state", config.node.root.display()).into());
    }
    let found = find(config, &availability, span)?;
    output::write(dir, config, &availability, span, &found)
}

fn assumed_delays() -> Result<BTreeMap<SourceId, i64>, Box<dyn Error>> {
    let delays = ASSUMED_DELAYS_MIN.iter();
    delays
        .map(|(source, minutes)| Ok((source.parse()?, minutes * 60)))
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
    let forecasts = match availability {
        Availability::Operational => kept(config, models, span)?,
        Availability::Simulated { delays_s } => assumed(config, models, span, delays_s)?,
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
    let mut others: Vec<&str> = forecasts.iter().map(|one| one.variant.as_str()).collect();
    others.sort_unstable();
    others.dedup();
    others.retain(|one| *one != control);

    let mut pairs = Vec::new();
    let mut add = |method: &str, variant: &str, family: Option<usize>| {
        for cutoff in span.cutoffs()? {
            let forecast = forecasts
                .iter()
                .find(|one| one.variant == variant && one.cutoff == cutoff);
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
    let methods = [control.to_owned()].into_iter();
    let families = families.into_iter().map(|(name, _)| name);
    let others = others.into_iter().map(str::to_owned);
    Ok(Findings {
        methods: methods.chain(families).chain(others).collect(),
        forecasts,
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
            let reproduced = (variant == control).then(|| repeat(config, models, cutoff, &frozen));
            let Frozen {
                snapshot,
                frozen_at,
                details,
                hours,
            } = frozen;
            found.push(Forecast {
                snapshot: Some(snapshot),
                reproduced,
                ..forecast(&variant, cutoff, frozen_at, Calculated { details, hours })?
            });
        }
    }
    Ok(found)
}

/// Calculates again from what the catalog knew at the cutoff.
fn repeat(
    config: &Loaded<ValleySettings>,
    models: (&SnapshotStore, &Catalog),
    cutoff: UtcHour,
    frozen: &Frozen,
) -> Reproduced {
    let Ok(again) = hut::calculate(config, models, cutoff, Arrivals::Kept) else {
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
    let of_cutoff = |cutoff: UtcHour| {
        let calculated = hut::calculate(config, models, cutoff, arrivals)?;
        let frozen_at = cutoff.start().into();
        forecast(Algorithm::Baseline1.id(), cutoff, frozen_at, calculated)
    };
    span.cutoffs()?.into_iter().map(of_cutoff).collect()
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
) -> Result<BTreeMap<UtcHour, Truth>, Box<dyn Error>> {
    let archive = Archive::open(&config.node.root, config.node.stream.clone())?;
    let station = &config.project.station;
    let hut = [ControlPoint::hut(station.location(), station.elevation_m)];
    let last = span.to.checked_add(i64::from(frames(config)) - 1)?;
    let last = last.min(span.as_of);
    let count = u32::try_from(last.hours_since(span.from))? + 1;
    let mut found = BTreeMap::new();
    for hour in span.from.range(count)? {
        let known = archive.known_at(span.as_of, label_window(hour)?)?;
        match temperatures(hour, span.as_of, &hut, &known, &KnownSeries::new()) {
            Ok(truths) => found.extend(truths.into_iter().map(|truth| (hour, truth))),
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
    forecast: Option<&Forecast>,
    truths: &BTreeMap<UtcHour, Truth>,
) -> Result<Vec<Pair>, Box<dyn Error>> {
    let mut pairs = Vec::new();
    for (frame, target) in (0..).zip(cutoff.range(frames(config))?) {
        let truth = truths.get(&target);
        let observed_at = truth.and_then(|truth| truth.observed_at);
        let (value, run) = match forecast {
            None => (Err("no_forecast"), None),
            Some(one) => {
                let hour = one.hours.iter().find(|hour| hour.start == target.start());
                let (value, run) = match family {
                    None => (
                        hour.and_then(|hour| hour.temperature.as_ref().ok().copied()),
                        None,
                    ),
                    Some(number) => voice(&one.details, hour, number)?,
                };
                let value = value.ok_or("no_model").and_then(|value| {
                    timely(cutoff, one.frozen_at, target, observed_at).map(|()| value)
                });
                (value, run)
            }
        };
        pairs.push(Pair {
            method: method.to_owned(),
            cutoff,
            frame,
            target,
            run,
            forecast: value,
            frozen_at: forecast.map(|one| one.frozen_at),
            truth: truth.map_or(Err("pending".to_owned()), |truth| {
                truth.value.map_err(|refusal| refusal.to_string())
            }),
            observed_at,
        });
    }
    Ok(pairs)
}

/// Whether the forecast was fixed before anybody could know the result. The current hour
/// is only a diagnosis, it is never ahead.
fn timely(
    cutoff: UtcHour,
    frozen_at: UtcInstant,
    target: UtcHour,
    observed_at: Option<UtcInstant>,
) -> Result<(), &'static str> {
    let target_at = UtcInstant::from(target.start());
    let known_from = observed_at.map_or(target_at, |time| time.min(target_at));
    if target > cutoff && frozen_at >= known_from {
        return Err("after_target");
    }
    Ok(())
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

//! Errors that the same series of forecasts had before, for the learned corrections.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use ala::core::PastPair;
use ala::domain::{Reading, Sha256Digest, UtcHour};
use ala::ingest::{Label, hourly_label, label_window};
use ala::store::{Archive, Frozen, FrozenHour, is_in_time};

/// Cutoffs of the forecasts whose hours may come into a window, counted back from the
/// present cutoff: at the same lead they are as far apart as the hours themselves.
const FIRST_H: i64 = 815;
const LAST_H: i64 = 96;

/// Measured temperatures of the hours before a cutoff, as they are known at it.
pub struct Labels(BTreeMap<UtcHour, Label>);

impl Labels {
    pub fn read(archive: &Archive, cutoff: UtcHour) -> Result<Self, Box<dyn Error>> {
        let mut found = BTreeMap::new();
        // The window of the last hour before the cutoff is closed already.
        for hour in cutoff
            .checked_add(-FIRST_H)?
            .range(u32::try_from(FIRST_H)?)?
        {
            let known = archive.known_at(cutoff, label_window(hour)?)?;
            found.extend(hourly_label(hour, cutoff, &known)?.map(|label| (hour, label)));
        }
        Ok(Self(found))
    }
}

/// Everything that makes two forecasts comparable apart from their times: what each part
/// of the temperature comes from. The way of the calculation is in the name of the variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Series(Vec<Option<(Sha256Digest, Vec<u32>)>>);

impl Series {
    pub fn digest(&self) -> Result<Sha256Digest, serde_json::Error> {
        Ok(Sha256Digest::of(serde_json::to_string(self)?.as_bytes()))
    }
}

/// Pair with the event of its measurement, so that the numbers can be found again.
pub struct Past {
    pub pair: PastPair,
    pub event: (String, u64),
    series: Series,
}

/// Errors of one series of forecasts by the lead.
pub struct History(Vec<Vec<Past>>);

impl History {
    /// Takes the forecasts of the former cutoffs one by one.
    pub fn read(
        labels: &Labels,
        cutoff: UtcHour,
        mut forecast: impl FnMut(UtcHour) -> Result<Option<Frozen>, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        let mut leads: Vec<Vec<Past>> = Vec::new();
        let count = u32::try_from(FIRST_H - LAST_H)? + 1;
        for former in cutoff.checked_add(-FIRST_H)?.range(count)? {
            let Some(forecast) = forecast(former)? else {
                continue;
            };
            let inputs = Inputs::new(&forecast)?;
            for (lead, hour) in forecast.hours.iter().enumerate() {
                if leads.len() <= lead {
                    leads.push(Vec::new());
                }
                // Such a forecast is before the measurement too, its window opens later.
                if !is_in_time(former, forecast.frozen_at, hour.start) {
                    continue;
                }
                let valid = UtcHour::try_from(hour.start)?;
                let (Ok(told), Some(label)) = (&hour.temperature, labels.0.get(&valid)) else {
                    continue;
                };
                let Reading::Valid(measured) = label.temperature else {
                    continue;
                };
                let past = Past {
                    pair: PastPair {
                        valid,
                        ready_at: forecast.frozen_at.max(label.ready_at),
                        forecast: *told,
                        measured,
                    },
                    event: (label.epoch.to_string(), label.id),
                    series: inputs.series(hour)?,
                };
                if let Some(pairs) = leads.get_mut(lead) {
                    pairs.push(past);
                }
            }
        }
        Ok(Self(leads))
    }

    /// Those of the same series and lead only.
    pub fn of(&self, lead: usize, series: &Series) -> Vec<&Past> {
        let pairs = self.0.get(lead).into_iter().flatten();
        pairs.filter(|past| past.series == *series).collect()
    }
}

/// Nodes of a model by their geometry and index.
pub type Nodes = BTreeSet<(String, u32)>;

/// Inputs of a forecast without what every run has of its own.
pub struct Inputs {
    /// Of the forecast itself, it has all sources together.
    runs: Vec<Sha256Digest>,
    /// Of a candidate, by the source.
    sources: Vec<Vec<Sha256Digest>>,
    /// Around the place, in the same order.
    nodes: Vec<Vec<Nodes>>,
}

#[derive(Deserialize)]
struct Details {
    #[serde(default)]
    runs: Vec<Run>,
    #[serde(default)]
    sources: Vec<Source>,
}

#[derive(Deserialize)]
struct Source {
    runs: Vec<Run>,
}

impl Source {
    fn nodes(&self) -> Vec<Nodes> {
        let of = |run: &Run| {
            let nodes = run.nodes.as_array().into_iter().flatten();
            let indexes = nodes.filter_map(|one| u32::try_from(one["index"].as_u64()?).ok());
            indexes.map(|one| (run.geometry.clone(), one)).collect()
        };
        self.runs.iter().map(of).collect()
    }
}

/// The geometry has the heights of the ground and what the supplier has done to them.
#[derive(Deserialize, Serialize)]
struct Run {
    source: String,
    access: Value,
    grid: String,
    geometry: String,
    fit: Option<String>,
    nodes: Value,
}

/// One of the three kinds: a blend, a mix or a single source.
#[derive(Deserialize)]
struct Hour {
    temperature: Option<Blend>,
    parts: Option<Vec<Part>>,
    #[serde(flatten)]
    single: Part,
}

#[derive(Deserialize)]
struct Blend {
    voices: Vec<Part>,
}

#[derive(Deserialize)]
struct Part {
    run: Option<usize>,
    #[serde(default)]
    nodes: Vec<u32>,
}

impl Inputs {
    pub fn new(forecast: &Frozen) -> Result<Self, Box<dyn Error>> {
        let details: Details = serde_json::from_str(&forecast.details)?;
        let digest = |run: &Run| Ok(Sha256Digest::of(serde_json::to_string(run)?.as_bytes()));
        let digests = |runs: &[Run]| runs.iter().map(digest).collect::<serde_json::Result<_>>();
        let sources = details.sources.iter().map(|source| digests(&source.runs));
        Ok(Self {
            runs: digests(&details.runs)?,
            sources: sources.collect::<Result<_, _>>()?,
            nodes: details.sources.iter().map(Source::nodes).collect(),
        })
    }

    /// Nodes that the hour of a candidate comes from, by the source.
    pub fn nodes(&self, hour: &FrozenHour) -> Result<Vec<Nodes>, Box<dyn Error>> {
        let hour: Hour = serde_json::from_str(&hour.details)?;
        let parts = hour.parts.unwrap_or_else(|| vec![hour.single]);
        let of = |(runs, part): (&Vec<Nodes>, Part)| {
            let nodes = part.run.and_then(|run| runs.get(run));
            nodes.cloned().unwrap_or_default()
        };
        Ok(self.nodes.iter().zip(parts).map(of).collect())
    }

    pub fn series(&self, hour: &FrozenHour) -> Result<Series, Box<dyn Error>> {
        let hour: Hour = serde_json::from_str(&hour.details)?;
        let of = |runs: &[Sha256Digest], part: Part| {
            let Some(run) = part.run else {
                return Ok(None);
            };
            let run = runs
                .get(run)
                .ok_or("an hour names a run that is not there")?;
            Ok::<_, Box<dyn Error>>(Some((*run, part.nodes)))
        };
        let parts: Result<_, _> = if let Some(blend) = hour.temperature {
            let voices = blend.voices.into_iter();
            voices.map(|voice| of(&self.runs, voice)).collect()
        } else {
            let parts = hour.parts.unwrap_or_else(|| vec![hour.single]);
            let parts = self.sources.iter().zip(parts);
            parts.map(|(runs, part)| of(runs, part)).collect()
        };
        Ok(Series(parts?))
    }
}

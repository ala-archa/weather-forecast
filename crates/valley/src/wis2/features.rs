//! Answers of the node: every number and every code of a report is a feature of its own.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};

use ala::domain::{Quality, SourceId, StationSample, StationSeries, UtcInstant};
use ala::ingest::wis2::STATIONS;

use crate::stations::{AnswerError, Question, Samples};

const NAME_MAX_LEN: usize = 200;
/// Some descriptions of clouds have more than two hundred characters.
const TEXT_MAX_LEN: usize = 2000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Collection {
    features: Vec<Feature>,
    number_matched: usize,
    number_returned: usize,
}

#[derive(Deserialize)]
struct Feature {
    id: String,
    geometry: Geometry,
    properties: Properties,
}

#[derive(Deserialize)]
struct Geometry {
    coordinates: Vec<f64>,
}

#[derive(Deserialize)]
struct Properties {
    name: String,
    #[serde(rename = "phenomenonTime")]
    phenomenon_time: String,
    #[serde(rename = "reportTime")]
    report_time: String,
    wigos_station_identifier: String,
    #[serde(deserialize_with = "told")]
    value: Option<f64>,
    #[serde(deserialize_with = "told")]
    description: Option<String>,
    units: String,
    #[serde(rename = "reportId")]
    report_id: String,
}

/// A null is a gap, but a property that is not there at all means another format.
fn told<'a, D: Deserializer<'a>, T: Deserialize<'a>>(from: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(from)
}

/// Reads the answer to a question about one station.
pub fn read(source: &SourceId, answer: &[u8], question: &Question) -> Result<Samples, AnswerError> {
    let all: Collection = serde_json::from_slice(answer)?;
    let came = all.features.len();
    if all.number_returned == came && all.number_matched > came {
        // A shorter window may fit.
        return Err(AnswerError::Refused(format!(
            "{came} of {} features came",
            all.number_matched
        )));
    }
    if all.number_returned != came || all.number_matched != came {
        return Err(AnswerError::Incomplete {
            what: question.channel.clone(),
            rows: came,
            counted: all.number_matched,
        });
    }
    let (from, to) = (question.window.0.into(), question.window.1.into());
    let mut reports = BTreeMap::<UtcInstant, BTreeMap<usize, Feature>>::new();
    for feature in all.features {
        let (reported_at, place) = place(&feature, question)?;
        if reported_at < from || reported_at > to {
            return Err(AnswerError::Contents("a report was not asked for"));
        }
        // The end of the time is always in the answer and never in the window.
        if reported_at == to {
            continue;
        }
        let report = reports.entry(reported_at).or_default();
        if report.insert(place, feature).is_some() {
            return Err(AnswerError::Contents("a part of a report comes twice"));
        }
    }
    let mut samples = Samples::new();
    for (reported_at, report) in reports {
        let mut layers = BTreeMap::new();
        for feature in report.into_values() {
            let (mut series, sample) = parse(source, feature, reported_at)?;
            let layer: &mut u32 = layers.entry((series.clone(), sample.since)).or_default();
            *layer += 1;
            if *layer > 1 {
                series.device = format!("{} layer {layer}", series.device).trim().to_owned();
            }
            samples.entry(series).or_default().push(sample);
        }
    }
    for samples in samples.values_mut() {
        samples.sort_by_key(|one| (one.observed_at, one.since));
    }
    Ok(samples)
}

/// When the report was made and which part of it the feature is.
fn place(feature: &Feature, question: &Question) -> Result<(UtcInstant, usize), AnswerError> {
    let properties = &feature.properties;
    if properties.wigos_station_identifier != question.channel {
        return Err(AnswerError::Contents("a station was not asked for"));
    }
    let place = feature
        .id
        .strip_prefix(&properties.report_id)
        .and_then(|rest| rest.strip_prefix('-')?.parse().ok())
        .ok_or(AnswerError::Contents(
            "a feature is not a part of its report",
        ))?;
    Ok((properties.report_time.parse()?, place))
}

fn parse(
    source: &SourceId,
    feature: Feature,
    reported_at: UtcInstant,
) -> Result<(StationSeries, StationSample), AnswerError> {
    let of = feature.properties;
    let (since, until) = match of.phenomenon_time.split_once('/') {
        Some((since, until)) => (Some(since.parse::<UtcInstant>()?), until),
        None => (None, of.phenomenon_time.as_str()),
    };
    if until.parse::<UtcInstant>()? != reported_at || since.is_some_and(|one| one >= reported_at) {
        return Err(AnswerError::Contents("a time does not end with its report"));
    }
    let is_clean = |text: &str, len| text.len() <= len && !text.contains(char::is_control);
    let text = of.description.filter(|text| !text.is_empty());
    if [&of.name, &of.units, &feature.id]
        .iter()
        .any(|name| name.is_empty() || !is_clean(name, NAME_MAX_LEN))
        || text
            .as_ref()
            .is_some_and(|text| !is_clean(text, TEXT_MAX_LEN))
    {
        return Err(AnswerError::Contents("a text is too long or not a text"));
    }
    let station = STATIONS
        .iter()
        .find(|one| one.wigos == of.wigos_station_identifier)
        .ok_or(AnswerError::Contents("a station is not known"))?;
    // Not always the height of the ground: for the pressure it is that of the barometer.
    let height = feature.geometry.coordinates.get(2);
    let series = StationSeries {
        source: source.clone(),
        station: station.site.name.to_owned(),
        channel: of.wigos_station_identifier,
        host: String::new(),
        device: height.map_or(String::new(), |height| format!("{height} m")),
        field: of.name,
        unit: of.units,
    };
    let qc = if of.value.is_some() || text.is_some() {
        Quality::Ok
    } else {
        Quality::Missing
    };
    let sample = StationSample {
        observed_at: reported_at,
        since,
        is_rounded: false,
        value: of.value,
        text,
        message: Some(feature.id),
        qc,
    };
    Ok((series, sample))
}

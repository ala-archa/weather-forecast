//! Reports of Kyrgyzhydromet from its node of WIS2.

mod features;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use url::Url;

use ala::domain::{Reading, SourceId, UtcInstant};
use ala::ingest::wis2::{STATIONS, WIS2, check_snow_depth, name_of, precipitation, read};
use ala::store::{KnownSample, KnownSeries, StationWindow};

use crate::download::Form;
use crate::stations::{AnswerError, Network, Question, Rules, Samples};

pub const HOST: &str = "https://wis2box.meteo.kg";
const PATH: &str = "/oapi/collections/\
                    urn:wmo:md:kg-kyrgyzhydromet:core.surface-based-observations.synop/items";
/// Of one answer. A week of a station has less than a thousand.
const FEATURES_MAX: usize = 5000;
const HOUR_S: i64 = 3600;
const DAY_S: i64 = 24 * HOUR_S;
const NANOS_PER_HOUR: f64 = 3600e9;

/// Stations to be asked: those of the settings or the usual ones.
pub fn stations(chosen: Option<&[String]>) -> Vec<String> {
    let usual = || STATIONS.iter().map(|one| one.wigos.to_owned()).collect();
    chosen.map_or_else(usual, <[String]>::to_vec)
}

pub struct Node {
    url: Url,
    stations: Vec<String>,
}

impl Node {
    pub fn new(host: &str, stations: Vec<String>) -> Result<Self, url::ParseError> {
        let url = Url::parse(host)?.join(PATH)?;
        Ok(Self { url, stations })
    }
}

impl Network for Node {
    const RULES: Rules = Rules {
        source: WIS2,
        // An hour more than the reports may be late, or every poll would leave a hole.
        overlap_s: 7 * HOUR_S,
        settle_s: 0,
        late_s: 6 * HOUR_S,
        reread_s: Some(3 * DAY_S),
        // The oldest report was 99 days old on 31 December 2026.
        kept_s: Some(95 * DAY_S),
        longest_s: 7 * DAY_S,
        shortest_s: 3 * HOUR_S,
    };

    fn channels(&self, _: StationWindow) -> BTreeMap<String, BTreeSet<String>> {
        let stations = self.stations.iter();
        stations.map(|one| (one.clone(), BTreeSet::new())).collect()
    }

    /// No filter by the name of a field: the node then forgets that of the station.
    fn request(&self, question: &Question) -> Result<(Url, Option<Form>), serde_json::Error> {
        let mut url = self.url.clone();
        let (from, to) = question.window;
        url.query_pairs_mut()
            .append_pair("f", "json")
            .append_pair("wigos_station_identifier", &question.channel)
            .append_pair("datetime", &format!("{from}/{to}"))
            .append_pair("limit", &FEATURES_MAX.to_string());
        Ok((url, None))
    }

    fn read(
        &self,
        source: &SourceId,
        answer: &[u8],
        question: &Question,
    ) -> Result<Samples, AnswerError> {
        features::read(source, answer, question)
    }
}

/// Tells how many reports every station has sent and what cannot be used of them. No
/// values, only their numbers.
pub fn summary(stations: &[String], known: &KnownSeries) -> Vec<String> {
    let mut lines = Vec::new();
    for station in stations {
        let name = format!("{} {station}", name_of(station));
        let mut times = BTreeSet::<UtcInstant>::new();
        let (mut impossible, mut sums, mut endless, mut odd_snow) = (0, 0, 0, 0);
        for (series, samples) in known.iter().filter(|(one, _)| one.channel == *station) {
            let has_come =
                |one: &&KnownSample| one.sample.value.is_some() || one.sample.text.is_some();
            let samples: Vec<_> = samples.iter().filter(has_come).collect();
            times.extend(samples.iter().map(|one| one.sample.observed_at));
            for one in &samples {
                let is_wrong = |reading| matches!(reading, Reading::Missing(_));
                match precipitation(series, &one.sample) {
                    Some(_) if one.sample.since.is_none() => endless += 1,
                    Some(amount) if amount.usable().is_some() => sums += 1,
                    Some(_) => impossible += 1,
                    None if read(series, &one.sample).is_some_and(is_wrong) => impossible += 1,
                    None => {}
                }
            }
            if series.field == "total_snow_depth" {
                let depths: Vec<_> = samples
                    .iter()
                    .filter_map(|one| {
                        let depth = *read(series, &one.sample)?.usable()?;
                        Some((one.sample.observed_at, depth))
                    })
                    .collect();
                odd_snow += check_snow_depth(&depths).len();
            }
        }
        let Some(last) = times.last() else {
            lines.push(format!("{name}: silent"));
            continue;
        };
        let pauses = times.iter().zip(times.iter().skip(1));
        let longest = pauses.map(|(one, next)| next.nanos_since(*one)).max();
        let longest = longest.map_or("unknown".to_owned(), |pause| {
            format!("{:.1} h", pause as f64 / NANOS_PER_HOUR)
        });
        lines.push(format!(
            "{name}: {} reports, longest pause {longest}, last {}, {sums} sums of precipitation, \
             {endless} without their length, {impossible} impossible values, \
             {odd_snow} doubtful depths of snow",
            times.len(),
            last.second(),
        ));
    }
    lines
}

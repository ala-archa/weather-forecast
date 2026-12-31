//! The ISOC network of stations around the area.

mod grafana;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use url::Url;

use ala::domain::{SourceId, StationSeries, UtcHour};
pub use ala::ingest::isoc::ISOC;
use ala::ingest::isoc::{STREAMS, Stream, density};
use ala::store::{KnownSample, KnownSeries, StationWindow};

use crate::download::Form;
use crate::stations::{AnswerError, Network, Question, Rules, Samples};

pub const HOST: &str = "https://dashboard.isoc.kg";
const PATH: &str = "/api/ds/query";
const HEADERS: &[(&str, &str)] = &[("x-grafana-org-id", "3")];
const HOUR_S: i64 = 3600;
const NANOS_PER_MINUTE: f64 = 60e9;

/// The public panel of the network.
pub struct Panel {
    url: Url,
}

impl Panel {
    pub fn new(host: &str) -> Result<Self, url::ParseError> {
        let url = Url::parse(host)?.join(PATH)?;
        Ok(Self { url })
    }
}

impl Network for Panel {
    const RULES: Rules = Rules {
        source: ISOC,
        overlap_s: 2 * HOUR_S,
        // Rows that come between the two results of one answer would contradict each other.
        settle_s: 60,
        late_s: 0,
        reread_s: None,
        kept_s: None,
        longest_s: 7 * 24 * HOUR_S,
        shortest_s: HOUR_S,
    };

    fn channels(&self, window: StationWindow) -> BTreeMap<String, BTreeSet<String>> {
        let mut topics = BTreeMap::<_, BTreeSet<_>>::new();
        for stream in STREAMS.iter().filter(|one| one.period.touches(window)) {
            topics
                .entry(stream.channel.to_owned())
                .or_default()
                .insert(stream.field.to_owned());
        }
        topics
    }

    fn request(&self, question: &Question) -> Result<(Url, Option<Form>), serde_json::Error> {
        let form = Form {
            json: grafana::json(question)?.into(),
            headers: HEADERS,
        };
        Ok((self.url.clone(), Some(form)))
    }

    fn read(
        &self,
        source: &SourceId,
        answer: &[u8],
        question: &Question,
    ) -> Result<Samples, AnswerError> {
        let rows = grafana::read(answer, question)?;
        let series = rows.into_iter().filter_map(|(tags, samples)| {
            let is_same =
                |stream: &&Stream| stream.channel == question.channel && stream.field == tags.field;
            // The station and the unit belong to the topic, whoever has delivered it.
            let stream = STREAMS.iter().find(is_same)?;
            let series = StationSeries {
                source: source.clone(),
                station: stream.site.name.to_owned(),
                channel: question.channel.clone(),
                host: tags.host,
                device: tags.device,
                field: tags.field,
                unit: stream.quantity.sent_unit().to_owned(),
            };
            Some((series, samples))
        });
        Ok(series.collect())
    }
}

/// Tells how dense every series is, first the approved ones, silent or not, then those
/// that nobody has approved. No values, only their numbers.
pub fn summary(known: &KnownSeries, window: StationWindow) -> Vec<String> {
    let mut lines = Vec::new();
    // Hours of the clock, the first and the last one may be incomplete.
    let end = window.1.checked_add(-1).unwrap_or(window.1);
    let hours = UtcHour::floor(end).hours_since(UtcHour::floor(window.0)) + 1;
    for stream in STREAMS.iter().filter(|one| one.period.touches(window)) {
        let name = format!(
            "{} {} {} {}",
            stream.site.name, stream.channel, stream.host, stream.field
        );
        let samples = known.iter().find(|(series, _)| stream.is(series));
        let Some((_, samples)) = samples else {
            lines.push(format!("{name}: silent"));
            continue;
        };
        let found = density(samples);
        let read = |one: &KnownSample| stream.quantity.read(one.sample.value);
        let good = samples.iter().filter(|one| read(one).usable().is_some());
        let last = samples.last().map(|one| one.sample.observed_at);
        lines.push(format!(
            "{name}: {} samples, {} without repeats, {} impossible, {} of {} hours, \
             longest pause {}, last {}",
            found.samples,
            found.without_repeats,
            found.samples - good.count(),
            found.hours,
            hours,
            found
                .longest_pause_ns
                .map_or("unknown".to_owned(), |pause| {
                    format!("{:.1} min", pause as f64 / NANOS_PER_MINUTE)
                }),
            last.map_or("unknown".to_owned(), |last| last.second().to_string()),
        ));
    }
    let foreign = known
        .iter()
        .filter(|(series, _)| !STREAMS.iter().any(|stream| stream.is(series)));
    for (series, samples) in foreign {
        lines.push(format!(
            "{} {} {} {} {}: not approved, {} samples are kept apart",
            series.station,
            series.channel,
            series.host,
            series.device,
            series.field,
            samples.len()
        ));
    }
    lines
}

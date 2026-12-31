//! Polls the network: first what is new, then the holes of the past.

use std::collections::{BTreeMap, BTreeSet};

use hyper::body::Bytes;
use thiserror::Error;
use url::Url;

use ala::domain::{
    Origin, Sha256Digest, SourceId, StationSeries, TimeError, UtcInstant, UtcSecond,
};
use ala::ingest::isoc::{ISOC, STREAMS, Stream};
use ala::store::{
    Channel, Gone, KnownSeries, Purpose, SnapshotStore, StationAnswer, StationWindow, Stations,
    StationsError, StoreError, Taken,
};

use super::grafana::{AnswerError, Question, Rows, read};
use crate::download::{Ask, DownloadError, Downloader, Failed, Form, Provider};
use crate::nwp::Now;

pub const HOST: &str = "https://dashboard.isoc.kg";
const PATH: &str = "/api/ds/query";
const HEADERS: &[(&str, &str)] = &[("x-grafana-org-id", "3")];
/// A week of the densest topic takes a tenth of it.
const ANSWER_MAX_BYTES: u64 = 4_000_000;
/// Read again every time, messages may come late.
const OVERLAP_S: i64 = 2 * 3600;
/// Rows that come between the two results of one answer would contradict each other.
const SETTLE_S: i64 = 60;
const LONGEST_S: i64 = 7 * 24 * 3600;
/// Windows with too many rows are not divided any further.
const SHORTEST_S: i64 = 3600;
/// Of one poll, the rest is left to the next one.
const HOLES_MAX: usize = 20;
/// The first answer that looks incomplete is not believed.
const ATTEMPTS: u32 = 2;

/// Ends the whole poll, another question would fail in the same way.
#[derive(Debug, Error)]
pub enum PollError {
    #[error("the time is not known")]
    Clock,
    #[error("the window is empty or not over yet")]
    Window,
    #[error(transparent)]
    Download(#[from] Failed),
    #[error(transparent)]
    Stations(StationsError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("question cannot be written: {0}")]
    Question(serde_json::Error),
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// Why a window of one topic stays a hole.
#[derive(Debug, Error)]
enum WindowError {
    #[error(transparent)]
    Stop(#[from] PollError),
    /// Mostly because of too many rows, a shorter window may do.
    #[error("{0}")]
    Refused(String),
    /// With the kept bytes, for whoever will look for the reason.
    #[error("{0}, answer {1}")]
    Answer(AnswerError, Sha256Digest),
    #[error("{0}")]
    Contents(StationsError),
}

impl From<StationsError> for WindowError {
    fn from(error: StationsError) -> Self {
        match error {
            StationsError::Vanished(_) | StationsError::Answer(_) => Self::Contents(error),
            StationsError::Clock => Self::Stop(PollError::Clock),
            other => Self::Stop(PollError::Stations(other)),
        }
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub taken: Taken,
    pub failures: Vec<Failure>,
    /// Holes that this poll had no turn for.
    pub waiting: usize,
    pub stopped: Option<PollError>,
}

impl Report {
    pub fn is_complete(&self) -> bool {
        self.failures.is_empty() && self.waiting == 0 && self.stopped.is_none()
    }
}

#[derive(Debug)]
pub struct Failure {
    pub channel: String,
    pub window: StationWindow,
    pub reason: String,
}

pub struct Poller {
    downloader: Downloader,
    provider: Provider,
    url: Url,
    source: SourceId,
    store: SnapshotStore,
    stations: Stations,
    now: Now,
    streams: &'static [Stream],
}

impl Poller {
    pub fn new(
        downloader: Downloader,
        host: &str,
        store: SnapshotStore,
        stations: Stations,
        now: Now,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            downloader,
            // One question at a time, that is what the owners of the panel can bear.
            provider: Provider::new(ISOC, Channel::Other, 1, 1),
            url: Url::parse(host)?.join(PATH)?,
            source: ISOC.parse()?,
            store,
            stations,
            now,
            streams: STREAMS,
        })
    }

    /// Asks for the last hours of every topic, then for what earlier polls have missed,
    /// the newest first.
    pub async fn poll(&mut self) -> Report {
        let mut report = Report::default();
        if let Err(error) = self.poll_all(&mut report).await {
            report.stopped = Some(error);
        }
        report
    }

    async fn poll_all(&mut self, report: &mut Report) -> Result<(), PollError> {
        let end = self.now()?.second().unix() - SETTLE_S;
        let last = (
            UtcSecond::from_unix(end - OVERLAP_S)?,
            UtcSecond::from_unix(end)?,
        );
        let topics = topics(self.streams, last);
        let mut holes = Vec::new();
        for (channel, fields) in &topics {
            // Before the first poll nothing was missed.
            let known_from = self.known_from(channel, fields)?;
            if let Some(from) = known_from.filter(|from| *from < last.0) {
                let found = self
                    .stations
                    .holes(&self.source, channel, fields, (from, last.0))
                    .map_err(PollError::Stations)?;
                let found = found.into_iter().flat_map(parts);
                holes.extend(found.map(|window| question(channel, fields, window)));
            }
        }
        for (channel, fields) in &topics {
            self.take(question(channel, fields, last), report).await?;
        }
        holes.sort_by_key(|hole| std::cmp::Reverse(hole.window.1));
        report.waiting = holes.len();
        for hole in holes.into_iter().take(HOLES_MAX) {
            self.take(hole, report).await?;
            report.waiting -= 1;
        }
        Ok(())
    }

    /// Asks for a given time of all topics, also for those that are not in use any more.
    pub async fn load(&mut self, (from, to): StationWindow) -> Report {
        let mut report = Report::default();
        if let Err(error) = self.load_all((from, to), &mut report).await {
            report.stopped = Some(error);
        }
        report
    }

    async fn load_all(
        &mut self,
        window: StationWindow,
        report: &mut Report,
    ) -> Result<(), PollError> {
        let end = self.now()?.second().unix() - SETTLE_S;
        if window.0 >= window.1 || window.1.unix() > end {
            return Err(PollError::Window);
        }
        for (channel, fields) in topics(self.streams, window) {
            for part in parts(window) {
                self.take(question(&channel, &fields, part), report).await?;
            }
        }
        Ok(())
    }

    /// What is known about a time by now.
    pub fn loaded(&self, window: StationWindow) -> Result<KnownSeries, StationsError> {
        self.stations.loaded(&self.source, window)
    }

    /// Lets the tests ask without a pause.
    #[cfg(test)]
    pub fn hurry(&mut self) {
        self.provider = Provider::new(ISOC, Channel::Other, 1, 1000);
    }

    #[cfg(test)]
    pub fn holes(&self, window: StationWindow) -> Vec<(String, StationWindow)> {
        let mut found = Vec::new();
        for (channel, fields) in topics(self.streams, window) {
            let holes = self.stations.holes(&self.source, &channel, &fields, window);
            let holes = holes.into_iter().flatten();
            found.extend(holes.map(|hole| (channel.clone(), hole)));
        }
        found
    }

    fn now(&self) -> Result<UtcInstant, PollError> {
        (self.now)().ok_or(PollError::Clock)
    }

    fn known_from(
        &self,
        channel: &str,
        fields: &BTreeSet<String>,
    ) -> Result<Option<UtcSecond>, PollError> {
        self.stations
            .covered_from(&self.source, channel, fields)
            .map_err(PollError::Stations)
    }

    /// A failure of one topic does not concern the others.
    async fn take(&mut self, question: Question, report: &mut Report) -> Result<(), PollError> {
        let mut parts = vec![question.window];
        while let Some(window) = parts.pop() {
            let part = Question {
                window,
                ..question.clone()
            };
            let reason = match self.window(&part).await {
                Ok(taken) => {
                    report.taken.new += taken.new;
                    report.taken.revised += taken.revised;
                    report.taken.withdrawn += taken.withdrawn;
                    report.taken.known += taken.known;
                    continue;
                }
                Err(WindowError::Refused(reason)) => match halves(window)? {
                    Some((earlier, later)) => {
                        parts.extend([earlier, later]);
                        continue;
                    }
                    None => WindowError::Refused(reason),
                },
                Err(WindowError::Stop(error)) => return Err(error),
                Err(error) => error,
            };
            // What is left would be refused in the same way.
            let from = parts.iter().map(|part| part.0).fold(window.0, Ord::min);
            report.failures.push(Failure {
                channel: question.channel.clone(),
                window: (from, window.1),
                reason: reason.to_string(),
            });
            break;
        }
        Ok(())
    }

    /// Asks again when the first answer looks incomplete.
    async fn window(&mut self, question: &Question) -> Result<Taken, WindowError> {
        let mut attempt = 1;
        let mut gone = Gone::new();
        loop {
            let is_last = attempt >= ATTEMPTS;
            attempt += 1;
            let bytes = self.ask(question).await?;
            let received_at = self.now()?;
            let rows = match read(&bytes, question) {
                Ok(rows) => rows,
                Err(AnswerError::Refused(reason)) => return Err(WindowError::Refused(reason)),
                Err(AnswerError::Incomplete { .. }) if !is_last => continue,
                Err(error) => {
                    let digest = self.store.put_object(&bytes).map_err(PollError::Store)?;
                    return Err(WindowError::Answer(error, digest));
                }
            };
            let is_empty = rows.is_empty();
            let answer = self.answer(question, rows, &bytes, received_at);
            if !is_last {
                gone = self.stations.missing_in(&answer)?;
                if is_empty || !gone.is_empty() {
                    continue;
                }
            }
            if self.stations.is_news(&answer)? {
                self.store.put_object(&bytes).map_err(PollError::Store)?;
            }
            let now = &self.now;
            let taken = self
                .stations
                .accept(Origin::Live, &answer, &gone, || now())?;
            return Ok(taken);
        }
    }

    async fn ask(&self, question: &Question) -> Result<Bytes, WindowError> {
        let ask = Ask {
            url: self.url.clone(),
            part: None,
            version: None,
            limit: ANSWER_MAX_BYTES,
            purpose: Purpose::Data,
        };
        let form = Form {
            json: question.json().map_err(PollError::Question)?.into(),
            headers: HEADERS,
        };
        match self.downloader.post(&self.provider, &ask, &form).await {
            Ok(answer) => Ok(answer.body),
            // The panel refuses a question with too many rows as a wrong one.
            Err(Failed {
                error: error @ (DownloadError::TooLarge(_) | DownloadError::Status(400)),
                ..
            }) => Err(WindowError::Refused(error.to_string())),
            Err(error) => Err(PollError::Download(error).into()),
        }
    }

    fn answer(
        &self,
        question: &Question,
        rows: Rows,
        bytes: &[u8],
        received_at: UtcInstant,
    ) -> StationAnswer {
        let series = rows.into_iter().filter_map(|(tags, samples)| {
            let is_same =
                |stream: &&Stream| stream.channel == question.channel && stream.field == tags.field;
            // The station and the unit belong to the topic, whoever has delivered it.
            let stream = self.streams.iter().find(is_same)?;
            let series = StationSeries {
                source: self.source.clone(),
                station: stream.site.name.to_owned(),
                channel: question.channel.clone(),
                host: tags.host,
                device: tags.device,
                field: tags.field,
                unit: stream.quantity.sent_unit().to_owned(),
            };
            Some((series, samples))
        });
        StationAnswer {
            source: self.source.clone(),
            channel: question.channel.clone(),
            fields: question.fields.clone(),
            window: question.window,
            series: series.collect(),
            sha256: Sha256Digest::of(bytes),
            received_at,
        }
    }
}

type Topics = BTreeMap<String, BTreeSet<String>>;

/// Topics with their fields that belong to a window.
fn topics(streams: &[Stream], window: StationWindow) -> Topics {
    let mut topics = Topics::new();
    for stream in streams.iter().filter(|one| one.period.touches(window)) {
        topics
            .entry(stream.channel.to_owned())
            .or_default()
            .insert(stream.field.to_owned());
    }
    topics
}

fn question(channel: &str, fields: &BTreeSet<String>, window: StationWindow) -> Question {
    Question {
        channel: channel.to_owned(),
        fields: fields.clone(),
        window,
    }
}

/// Pieces of a window that are short enough for one question.
fn parts((from, to): StationWindow) -> Vec<StationWindow> {
    let mut parts = Vec::new();
    let mut end = to;
    while end > from {
        let start = end
            .checked_add(-LONGEST_S)
            .map_or(from, |start| start.max(from));
        parts.push((start, end));
        end = start;
    }
    parts
}

fn halves((from, to): StationWindow) -> Result<Option<(StationWindow, StationWindow)>, TimeError> {
    let length = to.unix() - from.unix();
    if length <= SHORTEST_S {
        return Ok(None);
    }
    let middle = from.checked_add(length / 2)?;
    Ok(Some(((from, middle), (middle, to))))
}

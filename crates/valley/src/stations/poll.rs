//! Polls a network: first what is new, then the holes of the past.

use std::collections::BTreeSet;
use std::sync::Arc;

use hyper::body::Bytes;
use thiserror::Error;

use ala::domain::{Origin, Sha256Digest, SourceId, TimeError, UtcInstant, UtcSecond};
use ala::store::{
    Channel, Gone, KnownSeries, Purpose, SnapshotStore, StationAnswer, StationWindow, Stations,
    StationsError, StoreError, Taken,
};

use super::{AnswerError, Network, Question, Samples};
use crate::download::{Ask, DownloadError, Downloader, Failed, Provider};
use crate::nwp::Now;

/// Several times the largest answer to a usual question.
const ANSWER_MAX_BYTES: u64 = 4_000_000;
const REREAD_EVERY_S: i64 = 24 * 3600;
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
    /// Its silence would pass for measurements that are gone.
    #[error("the network has forgotten a part of the window")]
    Forgotten,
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

/// Why a window of one channel stays a hole.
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

pub struct Poller<N> {
    network: N,
    downloader: Arc<Downloader>,
    provider: Provider,
    source: SourceId,
    store: SnapshotStore,
    stations: Stations,
    now: Now,
}

impl<N: Network> Poller<N> {
    pub fn new(
        network: N,
        downloader: Arc<Downloader>,
        store: SnapshotStore,
        stations: Stations,
        now: Now,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let name = N::RULES.source;
        Ok(Self {
            network,
            downloader,
            // One question at a time, that is what the owners of a network can bear.
            provider: Provider::new(name, Channel::Other, 1, 1),
            source: name.parse()?,
            store,
            stations,
            now,
        })
    }

    /// Asks for the last hours of every channel, then for what earlier polls have missed,
    /// the newest first.
    pub async fn poll(&mut self) -> Report {
        let mut report = Report::default();
        if let Err(error) = self.poll_all(&mut report).await {
            report.stopped = Some(error);
        }
        report
    }

    async fn poll_all(&mut self, report: &mut Report) -> Result<(), PollError> {
        let now = self.now()?.second();
        let end = now.checked_add(-N::RULES.settle_s)?;
        let usual = (end.checked_add(-N::RULES.overlap_s)?, end);
        let (mut last, mut holes) = (Vec::new(), Vec::new());
        for (channel, fields) in self.network.channels(usual) {
            let reread = self.reread_from(&channel, now, end)?;
            let from = reread.unwrap_or(usual.0);
            // Before the first poll nothing was missed.
            if let Some(known_from) = self.known_from(&channel, &fields)? {
                let missed = (
                    oldest::<N>(now)?.map_or(known_from, |old| old.max(known_from)),
                    from,
                );
                let found = self
                    .stations
                    .holes(&self.source, &channel, &fields, missed)
                    .map_err(PollError::Stations)?;
                let found = found.into_iter().flat_map(parts::<N>);
                holes.extend(found.map(|window| question(&channel, &fields, window)));
            }
            last.push((question(&channel, &fields, (from, end)), reread.is_some()));
        }
        for (question, is_reread) in last {
            let channel = question.channel.clone();
            let is_taken = self.take(question, report).await?;
            if is_reread && is_taken {
                self.stations
                    .note_reread(&self.source, &channel, now)
                    .map_err(PollError::Stations)?;
            }
        }
        holes.sort_by_key(|hole| std::cmp::Reverse(hole.window.1));
        report.waiting = holes.len();
        for hole in holes.into_iter().take(HOLES_MAX) {
            self.take(hole, report).await?;
            report.waiting -= 1;
        }
        Ok(())
    }

    /// Asks for a given time of all channels, also for those that are not in use any more.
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
        let now = self.now()?.second();
        if window.0 >= window.1 || window.1 > now.checked_add(-N::RULES.settle_s)? {
            return Err(PollError::Window);
        }
        if oldest::<N>(now)?.is_some_and(|oldest| window.0 < oldest) {
            return Err(PollError::Forgotten);
        }
        for (channel, fields) in self.network.channels(window) {
            for part in parts::<N>(window) {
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
        self.provider = Provider::new(N::RULES.source, Channel::Other, 1, 1000);
    }

    #[cfg(test)]
    pub fn holes(&self, window: StationWindow) -> Vec<(String, StationWindow)> {
        let mut found = Vec::new();
        for (channel, fields) in self.network.channels(window) {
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

    /// Where to begin when it is time to read more than the last hours again.
    fn reread_from(
        &self,
        channel: &str,
        now: UtcSecond,
        end: UtcSecond,
    ) -> Result<Option<UtcSecond>, PollError> {
        let Some(reread_s) = N::RULES.reread_s else {
            return Ok(None);
        };
        let before = self
            .stations
            .reread_at(&self.source, channel)
            .map_err(PollError::Stations)?;
        let is_due = before.is_none_or(|before| now.unix() - before.unix() >= REREAD_EVERY_S);
        Ok(is_due.then(|| end.checked_add(-reread_s)).transpose()?)
    }

    /// Tells whether everything has come. A failure of one channel does not concern the
    /// others.
    async fn take(&mut self, question: Question, report: &mut Report) -> Result<bool, PollError> {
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
                Err(WindowError::Refused(reason)) => match halves::<N>(window)? {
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
            return Ok(false);
        }
        Ok(true)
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
            let samples = match self.network.read(&self.source, &bytes, question) {
                Ok(samples) => samples,
                Err(AnswerError::Refused(reason)) => return Err(WindowError::Refused(reason)),
                Err(AnswerError::Incomplete { .. }) if !is_last => continue,
                Err(error) => {
                    let digest = self.store.put_object(&bytes).map_err(PollError::Store)?;
                    return Err(WindowError::Answer(error, digest));
                }
            };
            let is_empty = samples.is_empty();
            let answer = self.answer(question, samples, &bytes, received_at)?;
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
        let (url, form) = self
            .network
            .request(question)
            .map_err(PollError::Question)?;
        let ask = Ask {
            url,
            part: None,
            version: None,
            limit: ANSWER_MAX_BYTES,
            purpose: Purpose::Data,
        };
        let answer = match &form {
            Some(form) => self.downloader.post(&self.provider, &ask, form).await,
            None => self.downloader.get(&self.provider, &ask).await,
        };
        match answer {
            Ok(answer) => Ok(answer.body),
            // ISOC refuses a question with too many rows as a wrong one.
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
        series: Samples,
        bytes: &[u8],
        received_at: UtcInstant,
    ) -> Result<StationAnswer, PollError> {
        Ok(StationAnswer {
            source: self.source.clone(),
            channel: question.channel.clone(),
            fields: question.fields.clone(),
            window: question.window,
            settled_until: received_at.second().checked_add(-N::RULES.late_s)?,
            series,
            sha256: Sha256Digest::of(bytes),
            received_at,
        })
    }
}

/// Before it the silence of a network says nothing.
fn oldest<N: Network>(now: UtcSecond) -> Result<Option<UtcSecond>, TimeError> {
    let kept = N::RULES.kept_s;
    kept.map(|kept_s| now.checked_add(-kept_s)).transpose()
}

fn question(channel: &str, fields: &BTreeSet<String>, window: StationWindow) -> Question {
    Question {
        channel: channel.to_owned(),
        fields: fields.clone(),
        window,
    }
}

/// Pieces of a window that are short enough for one question.
fn parts<N: Network>((from, to): StationWindow) -> Vec<StationWindow> {
    let mut parts = Vec::new();
    let mut end = to;
    while end > from {
        let start = end
            .checked_add(-N::RULES.longest_s)
            .map_or(from, |start| start.max(from));
        parts.push((start, end));
        end = start;
    }
    parts
}

fn halves<N: Network>(
    (from, to): StationWindow,
) -> Result<Option<(StationWindow, StationWindow)>, TimeError> {
    let length = to.unix() - from.unix();
    if length <= N::RULES.shortest_s {
        return Ok(None);
    }
    let middle = from.checked_add(length / 2)?;
    Ok(Some(((from, middle), (middle, to))))
}

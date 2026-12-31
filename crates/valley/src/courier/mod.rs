//! Exchange with the hut: releases go there, observations come back.
//!
//! The node there tells what it has, nothing kept here decides about the delivery. Only
//! the last release is of interest: what was missed during an outage is never sent.

mod client;

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use rustls::time_provider::TimeProvider;
use thiserror::Error;
use tokio::runtime;
use tokio::time::{self, Instant};

use ala::config::{Loaded, ValleySettings};
use ala::domain::{Seq, Sha256Digest, StreamId, UtcInstant};
use ala::node::{SharedClock, log};
use ala::store::{
    Accepted, Archive, ArchiveError, Cursor, Event, ReleaseError, ReleaseReader, StoredRelease,
};
use ala::wire::{
    Ack, BLOCK_BYTES, BlockId, MIN_HOURS, Manifest, Missing, Moment, Name, PAGE_SAMPLES, SyncStatus,
};

use self::client::{Client, LinkError, Session};
use crate::diary::Diary;

/// Pages of observations between two looks at the releases. A month without the link
/// leaves several hundred of them.
const PAGES_AT_ONCE: usize = 16;
const FIRST_DELAY: Duration = Duration::from_secs(2);
/// How soon a new release is noticed.
const LOOK_PERIOD: Duration = Duration::from_secs(1);
/// A refused release is offered again after it. The reason may be on the side of the
/// node, for example its clock.
const REFUSAL_PERIOD: Duration = Duration::from_secs(3600);
/// The node may ask to wait longer than usual, but not for ever.
const LONGEST_WAIT: Duration = Duration::from_secs(3600);
const CERTIFICATE_PERIOD: Duration = Duration::from_secs(24 * 3600);
const NANOS_PER_HOUR: i128 = 3600 * 1_000_000_000;

/// Refusals that go away by themselves although they are of the 4xx kind. The bytes
/// were damaged on the way, or the clocks of the nodes differ.
const PASSING: [&str; 3] = ["block_digest", "object_digest", "release_from_future"];

#[derive(Debug, Error)]
enum CourierError {
    #[error(transparent)]
    Link(#[from] LinkError),
    #[error(transparent)]
    Store(#[from] ReleaseError),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("the node expects stream {0}")]
    Stream(StreamId),
    #[error("the node does not know the time")]
    Clock,
    #[error("the node has accepted number {high_water}, release {seq} is not newer")]
    OldNumber { seq: Seq, high_water: u64 },
    #[error("the node describes release {0} in another way")]
    Answer(Seq),
}

/// Starts the delivery on its own thread. The largest number that the node has told to have
/// accepted is written to `high_water`.
pub fn start(
    config: &Loaded<ValleySettings>,
    outbox: PathBuf,
    archive: Archive,
    diary: Diary,
    high_water: Arc<AtomicU64>,
) -> Result<(), Box<dyn Error>> {
    let clock = SharedClock::open(config)?;
    let link = &config.node.link;
    let courier = Courier {
        client: Client::new(link, Arc::clone(&clock))?,
        outbox: ReleaseReader::new(outbox),
        archive,
        diary,
        high_water,
        noted: None,
        clock,
        stream: config.node.stream.clone(),
        poll: Duration::from_secs(link.poll_seconds.into()),
        max_delay: Duration::from_secs(link.max_backoff_s.into()),
        refused: None,
        confirmed: 0,
        acknowledged: None,
        journal_problem: None,
        effort: None,
    };
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    thread::Builder::new()
        .name("courier".to_owned())
        .spawn(move || runtime.block_on(courier.run()))?;
    Ok(())
}

struct Courier {
    client: Client,
    outbox: ReleaseReader,
    archive: Archive,
    diary: Diary,
    high_water: Arc<AtomicU64>,
    /// The last release whose delivery is written down.
    noted: Option<Seq>,
    clock: Arc<SharedClock>,
    stream: StreamId,
    poll: Duration,
    max_delay: Duration,
    /// The node does not want this release until the given time.
    refused: Option<(Sha256Digest, Instant)>,
    /// Blocks that the node has confirmed since the last failure.
    confirmed: u32,
    /// Events that the node knows to be kept here.
    acknowledged: Option<Cursor>,
    /// The last reported problem with the observations.
    journal_problem: Option<String>,
    /// Of the release that is being sent.
    effort: Option<Effort>,
}

/// What the delivery of one release has cost since the start of the server.
struct Effort {
    seq: Seq,
    attempts: u32,
    /// Whether the node has got them is not known when the link breaks.
    sent: HashSet<BlockId>,
    sent_again: u32,
}

impl Effort {
    fn new(seq: Seq) -> Self {
        Self {
            seq,
            attempts: 0,
            sent: HashSet::new(),
            sent_again: 0,
        }
    }

    fn note_block(&mut self, id: BlockId) {
        if !self.sent.insert(id) {
            self.sent_again += 1;
        }
    }
}

impl fmt::Display for Effort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            attempts,
            sent_again,
            ..
        } = self;
        write!(f, "attempts {attempts}, blocks sent again {sent_again}")
    }
}

/// What happened to a release that was being sent.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Active,
    /// A newer one is ready and this one is not worth finishing.
    Overtaken,
}

impl Courier {
    async fn run(mut self) {
        let mut delay = FIRST_DELAY;
        // The same problem is not repeated on every attempt.
        let mut problem = None;
        let mut failures = 0_u32;
        let mut next_check = Instant::now();
        loop {
            if Instant::now() >= next_check {
                self.check_certificate();
                next_check = Instant::now() + CERTIFICATE_PERIOD;
            }
            self.confirmed = 0;
            let seen = latest(&self.outbox);
            let collected = self.collect().await;
            let has_more = matches!(collected, Ok(true));
            let delivered = match collected {
                // Another attempt at once would only wait for the same time.
                Err(error @ CourierError::Link(LinkError::Connect(_))) => Err(error),
                collected => {
                    self.note_collected(collected);
                    self.deliver().await
                }
            };
            match delivered {
                Ok(()) => {
                    if problem.take().is_some() {
                        log(
                            "courier",
                            format_args!("the node answers again, failed attempts {failures}"),
                        );
                    }
                    failures = 0;
                    delay = FIRST_DELAY;
                    if !has_more {
                        wait_for_newer(&self.outbox, seen, self.poll).await;
                    }
                }
                Err(error) => {
                    failures = failures.saturating_add(1);
                    let text = error.to_string();
                    if problem.as_ref() != Some(&text) {
                        log("courier", format_args!("delivery is delayed: {text}"));
                        problem = Some(text);
                    }
                    let is_broken = matches!(&error, CourierError::Link(link) if link.is_broken());
                    // A link that breaks often still carries something each time.
                    if is_broken && self.confirmed > 0 {
                        delay = FIRST_DELAY;
                    }
                    let asked = match &error {
                        CourierError::Link(LinkError::Refused { retry_after, .. }) => *retry_after,
                        _ => None,
                    };
                    let wait = with_jitter(delay).max(asked.unwrap_or_default());
                    let wait = wait.min(LONGEST_WAIT);
                    if has_more && !is_broken && asked.is_none() {
                        // The problem does not concern the observations.
                        continue;
                    }
                    if is_broken || asked.is_some() {
                        time::sleep(wait).await;
                    } else if wait_for_newer(&self.outbox, seen, wait).await {
                        // The problem was with the previous release.
                        delay = FIRST_DELAY;
                        continue;
                    }
                    delay = (delay * 2).min(self.max_delay);
                }
            }
        }
    }

    fn check_certificate(&self) {
        if let Some(now) = self.clock.current_time() {
            self.client.identity().check(now);
        }
    }

    /// A problem with the observations must not stop the releases.
    fn note_collected(&mut self, collected: Result<bool, CourierError>) {
        let problem = collected.err().map(|error| error.to_string());
        if problem != self.journal_problem {
            match &problem {
                Some(text) => log("courier", format_args!("observations are delayed: {text}")),
                None => log("courier", "observations come again"),
            }
            self.journal_problem = problem;
        }
    }

    /// Takes the next events of the journal over a connection of its own. Tells whether
    /// there may be more of them.
    async fn collect(&mut self) -> Result<bool, CourierError> {
        let mut session = self.client.connect().await?;
        self.status(&mut session).await?;
        for _ in 0..PAGES_AT_ONCE {
            let cursor = self.archive.cursor()?;
            let page = match session.observations(cursor.as_ref()).await {
                // The journal is another one, or a part of it is removed.
                Err(LinkError::Refused {
                    status: 409 | 410, ..
                }) if cursor.is_some() => session.observations(None).await?,
                page => page?,
            };
            let clock = Arc::clone(&self.clock);
            let now = || clock.trusted();
            let received_at = now().ok_or(ArchiveError::Clock)?;
            let accepted = self.archive.accept(&page, received_at, now)?;
            report(&accepted, &page.epoch);
            self.acknowledge(&mut session).await?;
            if page.samples.len() < PAGE_SAMPLES {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn status(&self, session: &mut Session) -> Result<SyncStatus, CourierError> {
        let status = session.status().await?;
        if status.stream != self.stream {
            return Err(CourierError::Stream(status.stream));
        }
        self.high_water
            .fetch_max(status.high_water, Ordering::Relaxed);
        Ok(status)
    }

    /// Lets the node remove what is kept here.
    async fn acknowledge(&mut self, session: &mut Session) -> Result<(), CourierError> {
        let cursor = self.archive.cursor()?;
        if let Some(Cursor { epoch, through }) = &cursor
            && *through > 0
            && cursor != self.acknowledged
        {
            let ack = Ack {
                epoch: epoch.clone(),
                through: *through,
            };
            session.confirm(&ack).await?;
            self.acknowledged = cursor;
        }
        Ok(())
    }

    /// Brings the node to the last release over one connection.
    async fn deliver(&mut self) -> Result<(), CourierError> {
        let mut session = self.client.connect().await?;
        loop {
            let status = self.status(&mut session).await?;
            let Some(last) = self.outbox.active()? else {
                return Ok(());
            };
            let seq = last.manifest().release().seq;
            if status.active == seq.get() {
                // The answer to the last request may have been lost.
                self.note_delivered(seq);
                self.note_confirmed(seq);
                return Ok(());
            }
            if self.is_refused(last.manifest()) {
                return Ok(());
            }
            if !status.clock_ok {
                return Err(CourierError::Clock);
            }
            let (release, missing) = match self.unfinished(&mut session, &status, seq).await? {
                Some(found) => {
                    self.note_attempt(found.0.manifest().release().seq);
                    found
                }
                None if status.high_water >= seq.get() && status.pending != seq.get() => {
                    let high_water = status.high_water;
                    return Err(CourierError::OldNumber { seq, high_water });
                }
                None => {
                    self.note_attempt(seq);
                    let announced = session.announce(last.manifest()).await;
                    let Some(missing) = self.unless_refused(last.manifest(), announced)? else {
                        return Ok(());
                    };
                    (last, missing)
                }
            };
            let sent = self.send(&mut session, &release, &missing).await;
            let manifest = release.manifest();
            if self.unless_refused(manifest, sent)? == Some(Sent::Active) {
                let seq = manifest.release().seq;
                self.note_delivered(seq);
                self.note_confirmed(seq);
            }
        }
    }

    /// Another release than before means that the previous one is given up.
    fn note_attempt(&mut self, seq: Seq) {
        if let Some(last) = self.effort.take_if(|last| last.seq != seq) {
            let left = last.seq;
            log(
                "courier",
                format_args!("release {left} is overtaken, {last}"),
            );
        }
        self.effort.get_or_insert_with(|| Effort::new(seq)).attempts += 1;
    }

    fn note_delivered(&mut self, seq: Seq) {
        if let Some(effort) = self.effort.take_if(|effort| effort.seq == seq) {
            log(
                "courier",
                format_args!("release {seq} is delivered, {effort}"),
            );
        }
    }

    /// The node may have installed the release before this server has learned of it, so
    /// its status counts as well.
    fn note_confirmed(&mut self, seq: Seq) {
        if self.noted == Some(seq) {
            return;
        }
        let event = Event::Confirmed {
            stream: self.stream.clone(),
            seq,
            recipient: self.client.host().to_owned(),
        };
        if let Some(now) = self.clock.trusted()
            && self.diary.note(event, now)
        {
            self.noted = Some(seq);
        }
    }

    /// An earlier release that the node has nearly received.
    async fn unfinished(
        &self,
        session: &mut Session,
        status: &SyncStatus,
        last: Seq,
    ) -> Result<Option<(StoredRelease, Missing)>, CourierError> {
        let Ok(pending) = Seq::try_from(status.pending) else {
            return Ok(None);
        };
        if pending >= last {
            return Ok(None);
        }
        // It may be removed here already, then only the last one is left.
        let Ok(Some(release)) = self.outbox.release(pending) else {
            return Ok(None);
        };
        if self.is_refused(release.manifest()) {
            return Ok(None);
        }
        let missing = session.missing(pending).await?;
        let is_same = missing.manifest_sha256 == release.manifest().sha256();
        Ok(
            (is_same && self.is_worth_finishing(release.manifest(), missing.count()))
                .then_some((release, missing)),
        )
    }

    async fn send(
        &mut self,
        session: &mut Session,
        release: &StoredRelease,
        missing: &Missing,
    ) -> Result<Sent, CourierError> {
        let manifest = release.manifest();
        let seq = manifest.release().seq;
        if missing.seq != seq || missing.manifest_sha256 != manifest.sha256() {
            return Err(CourierError::Answer(seq));
        }
        let mut left = missing.count();
        for object in &missing.missing {
            if latest(&self.outbox).is_some_and(|last| last > seq)
                && !self.is_worth_finishing(manifest, left)
            {
                return Ok(Sent::Overtaken);
            }
            let entry = manifest
                .objects()
                .iter()
                .find(|entry| entry.id == object.id);
            let bytes = release.packed(entry.ok_or(CourierError::Answer(seq))?)?;
            let blocks: Vec<_> = bytes.chunks(BLOCK_BYTES as usize).collect();
            for &block in &object.blocks {
                let part = blocks.get(block as usize);
                let part = part.ok_or(CourierError::Answer(seq))?;
                let id = BlockId {
                    object: object.id,
                    block,
                };
                if let Some(effort) = &mut self.effort {
                    effort.note_block(id);
                }
                session.put_block(seq, id, part).await?;
                left -= 1;
                self.confirmed += 1;
            }
        }
        session.commit(seq, manifest.sha256()).await?;
        Ok(Sent::Active)
    }

    fn is_refused(&self, manifest: &Manifest) -> bool {
        self.refused
            .is_some_and(|(sha256, until)| sha256 == manifest.sha256() && Instant::now() < until)
    }

    /// Sets aside a release that the node refuses, the next one may do better.
    fn unless_refused<T, E: Into<CourierError>>(
        &mut self,
        manifest: &Manifest,
        result: Result<T, E>,
    ) -> Result<Option<T>, CourierError> {
        match result.map_err(Into::into) {
            Err(CourierError::Link(LinkError::Refused { status, error, .. }))
                if matches!(status, 400 | 413 | 422) && !PASSING.contains(&error.as_str()) =>
            {
                let seq = manifest.release().seq;
                log("courier", format_args!("release {seq} is refused: {error}"));
                self.effort = None;
                self.refused = Some((manifest.sha256(), Instant::now() + REFUSAL_PERIOD));
                if let Some(now) = self.clock.trusted() {
                    let event = Event::Refused {
                        stream: self.stream.clone(),
                        seq,
                        recipient: self.client.host().to_owned(),
                        reason: error,
                    };
                    self.diary.note(event, now);
                }
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    fn is_worth_finishing(&self, manifest: &Manifest, left: usize) -> bool {
        matches!(self.clock.moment(), Ok(Moment::Trusted(now)) if is_worth(manifest, left, now))
    }
}

fn report(accepted: &Accepted, epoch: &Name) {
    if accepted.is_new_epoch {
        log("courier", format_args!("journal {epoch} is read"));
    }
    if let Some((first, last)) = accepted.lost {
        log(
            "courier",
            format_args!("events {first} to {last} of journal {epoch} are lost"),
        );
    }
}

/// Number of the last release, an unreadable one is reported by the delivery.
fn latest(outbox: &ReleaseReader) -> Option<Seq> {
    let active = outbox.active().ok().flatten()?;
    Some(active.manifest().release().seq)
}

/// Waits, but not longer than until a new release. Tells whether there is one.
async fn wait_for_newer(outbox: &ReleaseReader, seen: Option<Seq>, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while latest(outbox) == seen {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        time::sleep(LOOK_PERIOD.min(left)).await;
    }
    true
}

/// Continuous releases must not push out one that is nearly received, as long as it
/// still has a full window.
fn is_worth(manifest: &Manifest, left: usize, now: UtcInstant) -> bool {
    let total: usize = manifest
        .objects()
        .iter()
        .map(|entry| entry.blocks().count())
        .sum();
    let hours = manifest.hours() as i128 * NANOS_PER_HOUR;
    let passed = now.nanos_since(manifest.release().anchor.start().into());
    left * 2 <= total && hours - passed >= i128::from(MIN_HOURS) * NANOS_PER_HOUR
}

/// From three quarters to the whole, so that repeated attempts do not fall in step.
fn with_jitter(delay: Duration) -> Duration {
    let random = RandomState::new().build_hasher().finish();
    let share = (random % 1000) as f64 / 1000.0;
    delay.mul_f64(0.75 + share / 4.0)
}

#[cfg(test)]
mod tests;

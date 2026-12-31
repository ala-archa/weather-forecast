//! Events of the forecasts for the reports. No failure here stops the server.

use std::path::Path;

use ala::domain::{UtcHour, UtcInstant};
use ala::node::log;
use ala::store::{Admission, Event, EventError, EventLog};
use ala::wire::Manifest;

pub struct Diary {
    events: Option<EventLog>,
    /// The same problem is not repeated on every event.
    problem: Option<String>,
}

impl Diary {
    pub fn open(root: &Path) -> Self {
        let mut diary = Self {
            events: None,
            problem: None,
        };
        match EventLog::open(root) {
            Ok(events) => diary.events = Some(events),
            Err(error) => diary.report(&error),
        }
        diary
    }

    /// Writes down what has happened just now. Tells whether it is kept.
    pub fn note(&mut self, event: Event, now: UtcInstant) -> bool {
        self.note_all(&[(event, now)], now)
    }

    /// Writes down that a release waits for the delivery. Again it changes nothing.
    pub fn note_release(&mut self, manifest: &Manifest, now: UtcInstant) {
        let release = manifest.release();
        let event = Event::Released {
            stream: release.stream.clone(),
            seq: release.seq,
            manifest: manifest.sha256(),
            cutoff: Some(release.anchor),
        };
        self.note(event, now);
    }

    /// Hours between two closed cutoffs, at which the server did not work.
    pub fn note_missed(&mut self, last: UtcHour, next: UtcHour, now: UtcInstant) {
        let missed: Vec<_> = (1..next.hours_since(last))
            .filter_map(|hours| last.checked_add(hours).ok())
            .map(|cutoff| (Event::Missed { cutoff }, cutoff.start().into()))
            .collect();
        self.note_all(&missed, now);
    }

    fn note_all(&mut self, events: &[(Event, UtcInstant)], now: UtcInstant) -> bool {
        let Some(log_file) = &mut self.events else {
            return false;
        };
        match log_file.register(events, now) {
            Ok(admissions) => {
                self.problem = None;
                for ((event, _), admission) in events.iter().zip(admissions) {
                    if admission == Admission::Conflict {
                        log("events", format_args!("contradiction: {event:?}"));
                    }
                }
                true
            }
            Err(error) => {
                self.report(&error);
                false
            }
        }
    }

    fn report(&mut self, error: &EventError) {
        let text = error.to_string();
        if self.problem.as_ref() != Some(&text) {
            log("events", format_args!("reports will have a gap: {text}"));
            self.problem = Some(text);
        }
    }
}

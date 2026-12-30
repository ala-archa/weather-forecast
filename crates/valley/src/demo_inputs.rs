//! Synthetic model output of the test stand.

use std::error::Error;
use std::path::Path;

use ala::domain::{Sha256Digest, UtcSecond};
use ala::ingest::{Decoder, DemoDecoder, LocalItem, LocalSource};
use ala::node::{TrustedClock, log};
use ala::store::{Admission, Ledger, SnapshotStore};

/// Takes over the directory of the stand whenever its index changes.
pub struct DemoInputs {
    source: LocalSource,
    taken: Option<Sha256Digest>,
    /// Last reported problem, the same one is not repeated on every tick.
    problem: Option<String>,
}

impl DemoInputs {
    pub fn new(dir: &Path) -> Self {
        Self {
            source: LocalSource::new(dir),
            taken: None,
            problem: None,
        }
    }

    /// Bad data are reported and skipped, only a failure of the node itself is an error.
    pub fn receive(
        &mut self,
        clock: &mut TrustedClock,
        store: &SnapshotStore,
        ledger: &mut Ledger,
    ) -> Result<(), Box<dyn Error>> {
        let revision = match self.source.revision() {
            Ok(revision) if self.taken == Some(revision) => return Ok(()),
            Ok(revision) => revision,
            Err(error) => {
                self.report(error.to_string());
                return Ok(());
            }
        };
        let items = match self.source.read() {
            Ok(items) => items,
            Err(error) => {
                self.report(error.to_string());
                return Ok(());
            }
        };
        let (mut new, mut repeated, mut rejected) = (0, 0, 0);
        for item in items {
            // Without trusted time nothing can be admitted, the next tick starts again.
            let Ok(now) = clock.now() else {
                return Ok(());
            };
            if let Err(reason) = check(&item, now) {
                let (source, key) = (&item.record.source, &item.record.key);
                log("valley", format_args!("{source} {key} rejected: {reason}"));
                rejected += 1;
                continue;
            }
            store.put_object(&item.content)?;
            // Decoding and writing took time, the record was not ready before.
            let Ok(ready) = clock.now() else {
                return Ok(());
            };
            match ledger.admit(item.record, ready)? {
                Admission::New(_) => new += 1,
                Admission::Repeated(_) => repeated += 1,
            }
        }
        self.taken = Some(revision);
        self.problem = None;
        log(
            "valley",
            format_args!("inputs: {new} new, {repeated} repeated, {rejected} rejected"),
        );
        Ok(())
    }

    fn report(&mut self, problem: String) {
        if self.problem.as_ref() != Some(&problem) {
            log(
                "valley",
                format_args!("inputs are not available: {problem}"),
            );
            self.problem = Some(problem);
        }
    }
}

fn check(item: &LocalItem, now: UtcSecond) -> Result<(), String> {
    let messages = DemoDecoder
        .decode(&item.content)
        .map_err(|error| error.to_string())?;
    match messages.iter().find(|message| message.run > now) {
        Some(message) => Err(format!("run {} is in the future", message.run)),
        None => Ok(()),
    }
}

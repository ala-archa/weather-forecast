#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use super::*;

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir();
        let dir = base.join(format!("ala-archive-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn open(&self) -> Archive {
        Archive::open(&self.0, "demo-compact-v1".parse().unwrap()).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn at(text: &str) -> UtcInstant {
    format!("2026-12-30T{text}Z").parse().unwrap()
}

fn hour(text: &str) -> UtcHour {
    UtcHour::floor(at(&format!("{text}:00:00")).second())
}

fn event(id: u64, observed: &str, value: f64, qc: Quality) -> Sample {
    Sample {
        id,
        source: "hut".parse().unwrap(),
        key: "bsbmp_temp_celsius".parse().unwrap(),
        unit: "degC".parse().unwrap(),
        observed_at: at(observed),
        received_at: at(observed),
        value: Some(value),
        qc,
    }
}

fn good(id: u64) -> Sample {
    event(id, &format!("09:{:02}:00", id % 60), id as f64, Quality::Ok)
}

fn page(epoch: &str, oldest: u64, samples: Vec<Sample>) -> Page {
    Page {
        epoch: epoch.parse().unwrap(),
        oldest,
        next_after: samples.last().map_or(oldest - 1, |one| one.id),
        samples,
        frames: Vec::new(),
    }
}

fn take(archive: &mut Archive, page: &Page, time: UtcInstant) -> Accepted {
    archive.accept(page, time, || Some(time)).unwrap()
}

fn known(archive: &Archive, cutoff: &str) -> Vec<Received> {
    let day = (at("00:00:00"), at("23:59:59"));
    archive.known_at(hour(cutoff), day).unwrap()
}

fn count(archive: &Archive, table: &str) -> i64 {
    let query = format!("SELECT count(*) FROM {table}");
    archive
        .database
        .query_row(&query, [], |row| row.get(0))
        .unwrap()
}

#[test]
fn repeated_page_changes_nothing() {
    let root = Root::new("repeat");
    let mut archive = root.open();
    assert_eq!(archive.cursor().unwrap(), None);
    let one = page("a", 1, vec![good(1), good(2)]);
    let accepted = take(&mut archive, &one, at("10:00:01"));
    assert!(accepted.is_new_epoch && accepted.events == 2 && accepted.lost.is_none());
    let through = |archive: &Archive| {
        let cursor = archive.cursor().unwrap().unwrap();
        (cursor.epoch.to_string(), cursor.through)
    };
    assert_eq!(through(&archive), ("a".to_owned(), 2));
    archive.close(hour("12")).unwrap();
    let before = known(&archive, "12");
    drop(archive);

    // The answer about the first attempt was lost, even with a restart in between.
    let mut archive = root.open();
    let more = page("a", 1, vec![good(1), good(2), good(3)]);
    let accepted = take(&mut archive, &more, at("11:30:00"));
    assert_eq!(
        accepted,
        Accepted {
            events: 1,
            ..Accepted::default()
        }
    );
    assert_eq!(through(&archive), ("a".to_owned(), 3));
    let after = known(&archive, "12");
    // The third one came after the cutoff was closed.
    assert_eq!(after, before);
    assert!(after.iter().all(|one| one.received_at == at("10:00:01")));
    take(&mut archive, &one, at("11:31:00"));
    assert_eq!(through(&archive), ("a".to_owned(), 3));
    assert_eq!(count(&archive, "events"), 3);
}

#[test]
fn other_contents_stop_the_whole_page() {
    let root = Root::new("conflict");
    let mut archive = root.open();
    take(&mut archive, &page("a", 1, vec![good(1)]), at("10:00:00"));
    let changes: [fn(&mut Sample); 5] = [
        |one| one.source = "other".parse().unwrap(),
        |one| one.value = Some(9.0),
        |one| one.qc = Quality::Suspect,
        |one| one.received_at = at("09:59:00"),
        |one| one.observed_at = at("09:59:00"),
    ];
    for change in changes {
        let mut other = good(1);
        change(&mut other);
        let bad = page("a", 1, vec![other, good(2)]);
        let refused = archive.accept(&bad, at("10:01:00"), || Some(at("10:01:00")));
        assert!(matches!(refused, Err(ArchiveError::Conflict { id: 1, .. })));
        // The same attempt again leaves no other trace.
        archive
            .accept(&bad, at("10:02:00"), || Some(at("10:02:00")))
            .unwrap_err();
    }
    assert_eq!(archive.cursor().unwrap().unwrap().through, 1);
    assert_eq!(count(&archive, "events"), 1);
    assert_eq!(count(&archive, "conflicts"), 5);
    // Events before the wrong one are not kept either.
    take(&mut archive, &page("b", 5, vec![good(5)]), at("10:03:00"));
    let mut other = good(5);
    other.value = Some(9.0);
    let bad = page("b", 1, vec![good(4), other]);
    archive
        .accept(&bad, at("10:04:00"), || Some(at("10:04:00")))
        .unwrap_err();
    assert_eq!(count(&archive, "events"), 2);
    archive.close(hour("11")).unwrap();
    assert_eq!(known(&archive, "11")[0].sample, good(1));
}

#[test]
fn values_come_exactly_as_they_were_sent() {
    // A fast parser loses the last bit of some of them.
    let mut number = 1_u64;
    for _ in 0..2000 {
        number = number
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let value = -70.0 + (number >> 11) as f64 / 2_f64.powi(53) * 125.0;
        let text = serde_json::to_string(&value).unwrap();
        assert_eq!(
            serde_json::from_str::<f64>(&text).unwrap().to_bits(),
            value.to_bits()
        );
    }
}

#[test]
fn lost_events_and_a_new_journal_are_noted() {
    let root = Root::new("losses");
    let mut archive = root.open();
    take(
        &mut archive,
        &page("a", 1, vec![good(1), good(2)]),
        at("10:00:00"),
    );
    // The hut has removed 3 to 6.
    let accepted = take(&mut archive, &page("a", 7, vec![good(7)]), at("10:01:00"));
    assert_eq!(accepted.lost, Some((3, 6)));
    // Everything is removed, only the numbers go on.
    let accepted = take(&mut archive, &page("a", 11, Vec::new()), at("10:02:00"));
    assert_eq!(accepted.lost, Some((8, 10)));
    assert_eq!(archive.cursor().unwrap().unwrap().through, 10);

    let accepted = take(&mut archive, &page("b", 1, vec![good(1)]), at("10:03:00"));
    assert!(accepted.is_new_epoch && accepted.lost.is_none());
    let cursor = archive.cursor().unwrap().unwrap();
    assert_eq!(
        (cursor.epoch.to_string().as_str(), cursor.through),
        ("b", 1)
    );
    // An earlier journal may be restored from a copy.
    let known_part = page("a", 7, vec![good(7)]);
    assert_eq!(take(&mut archive, &known_part, at("10:03:30")).events, 0);
    let cursor = archive.cursor().unwrap().unwrap();
    assert_eq!(
        (cursor.epoch.to_string().as_str(), cursor.through),
        ("a", 10)
    );
    let accepted = take(&mut archive, &page("a", 11, vec![good(11)]), at("10:04:00"));
    assert_eq!(
        accepted,
        Accepted {
            events: 1,
            ..Accepted::default()
        }
    );
    assert_eq!(archive.cursor().unwrap().unwrap().through, 11);
    assert_eq!(
        (count(&archive, "losses"), count(&archive, "epochs")),
        (2, 2)
    );
    // Other streams have journals of their own.
    let other = Archive::open(&root.0, "other".parse().unwrap()).unwrap();
    assert_eq!(other.cursor().unwrap(), None);
}

#[test]
fn closed_cutoff_never_changes() {
    let root = Root::new("cutoff");
    let mut archive = root.open();
    let qualities = |found: &[Received]| found.iter().map(|one| one.sample.qc).collect::<Vec<_>>();
    // Exactly at the cutoff and a millisecond later.
    take(
        &mut archive,
        &page("a", 1, vec![event(1, "10:30:00", -5.0, Quality::Ok)]),
        at("11:00:00"),
    );
    let withdrawn = event(2, "10:30:00", -5.0, Quality::Suspect);
    take(
        &mut archive,
        &page("a", 1, vec![withdrawn]),
        at("11:00:00.001"),
    );
    assert!(matches!(
        archive.known_at(hour("11"), (at("00:00:00"), at("23:00:00"))),
        Err(ArchiveError::CutoffOpen(_))
    ));
    archive.close(hour("12")).unwrap();
    assert_eq!(qualities(&known(&archive, "11")), [Quality::Ok]);
    // There is no way back to the earlier revision.
    assert_eq!(qualities(&known(&archive, "12")), [Quality::Suspect]);

    // A clock that shows an earlier time cannot reach into a closed hour. An earlier
    // cutoff does not open it again.
    archive.close(hour("10")).unwrap();
    let late = event(3, "11:10:00", -6.0, Quality::Ok);
    take(&mut archive, &page("a", 1, vec![late]), at("11:20:00"));
    assert_eq!(known(&archive, "12").len(), 1);
    archive.close(hour("13")).unwrap();
    let found = known(&archive, "13");
    assert_eq!(found.len(), 2);
    assert_eq!(found[1].received_at, at("11:20:00"));
    assert_eq!(found[1].ready_at, at("12:00:00.000000001"));
}

#[test]
fn time_after_the_cutoff_is_used_only_when_it_is_unreliable() {
    let root = Root::new("future");
    let mut archive = root.open();
    let events = vec![
        event(1, "11:00:00", 1.0, Quality::Ok),
        event(2, "11:00:01", 2.0, Quality::Ok),
        event(3, "11:00:02", 3.0, Quality::ClockUnknown),
    ];
    take(&mut archive, &page("a", 1, events), at("10:59:00"));
    archive.close(hour("12")).unwrap();
    let ids = |cutoff| {
        let found = known(&archive, cutoff);
        found.iter().map(|one| one.sample.id).collect::<Vec<_>>()
    };
    assert_eq!(ids("11"), [1, 3]);
    assert_eq!(ids("12"), [1, 2, 3]);
}

#[test]
fn same_measurement_in_a_new_journal_corrects_nothing() {
    let root = Root::new("new-journal");
    let mut archive = root.open();
    take(
        &mut archive,
        &page(
            "a",
            1,
            vec![good(5)]
                .into_iter()
                .map(|mut one| {
                    one.id = 1;
                    one
                })
                .collect(),
        ),
        at("10:00:00"),
    );
    let mut again = good(5);
    (again.id, again.qc) = (1, Quality::ClockUnknown);
    take(
        &mut archive,
        &page("b", 1, vec![again.clone()]),
        at("10:10:00"),
    );
    archive.close(hour("11")).unwrap();
    let found = known(&archive, "11");
    assert_eq!((found.len(), found[0].sample.qc), (1, Quality::Ok));
    // Another value is a correction.
    (again.id, again.value, again.qc) = (2, Some(7.0), Quality::Ok);
    take(&mut archive, &page("b", 1, vec![again]), at("10:20:00"));
    archive.close(hour("12")).unwrap();
    assert_eq!(known(&archive, "12")[0].sample.value, Some(7.0));
    assert_eq!(count(&archive, "events"), 3);
    // So are a return to the first value and a withdrawal in the same journal.
    let mut again = good(5);
    for (id, qc, cutoff) in [(3, Quality::Ok, "13"), (4, Quality::Suspect, "14")] {
        (again.id, again.qc) = (id, qc);
        take(
            &mut archive,
            &page("b", 1, vec![again.clone()]),
            at("12:20:00"),
        );
        archive.close(hour(cutoff)).unwrap();
        assert_eq!(known(&archive, cutoff)[0].sample, again);
    }
}

#[test]
fn wrong_pages_and_an_unknown_time_are_refused() {
    let root = Root::new("wrong");
    let mut archive = root.open();
    let gap = page("a", 1, vec![good(1), good(3)]);
    let older = page("a", 5, vec![good(4)]);
    let zero = Page {
        next_after: 0,
        oldest: 0,
        ..page("a", 1, Vec::new())
    };
    let next = Page {
        next_after: 9,
        ..page("a", 1, vec![good(1)])
    };
    let mut empty = good(1);
    empty.value = None;
    let empty = page("a", 1, vec![empty]);
    for bad in [gap, older, zero, next, empty] {
        let refused = archive.accept(&bad, at("10:00:00"), || Some(at("10:00:00")));
        assert!(matches!(refused, Err(ArchiveError::Page(_))), "{bad:?}");
    }
    let refused = archive.accept(&page("a", 1, vec![good(1)]), at("10:00:00"), || None);
    assert!(matches!(refused, Err(ArchiveError::Clock)));
    assert_eq!(archive.cursor().unwrap(), None);
    assert_eq!(count(&archive, "epochs"), 0);
}

#[test]
fn cutoff_and_events_wait_for_each_other() {
    let root = Root::new("threads");
    let mut archive = root.open();
    let other = root.open();
    other.database.busy_timeout(Duration::ZERO).unwrap();
    // Asked for the time while the page is being kept, the other thread cannot close.
    let accepted = archive.accept(&page("a", 1, vec![good(1)]), at("10:59:59"), || {
        assert!(other.close(hour("11")).is_err());
        Some(at("10:59:59"))
    });
    assert_eq!(accepted.unwrap().events, 1);
    other.close(hour("11")).unwrap();
    assert_eq!(known(&archive, "11").len(), 1);
}

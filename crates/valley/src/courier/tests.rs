#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use http_body_util::BodyExt;
use hyper::body::Bytes;

use std::fs;

use ala::store::ReleaseStore;
use ala::wire::Expected;

use super::*;
use crate::pace::Pace;

const RELEASE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-rust-spec-v1.0/fixtures/complete"
);

fn manifest() -> Manifest {
    Manifest::parse(fs::read(format!("{RELEASE}/manifest.json")).unwrap()).unwrap()
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = runtime::Builder::new_current_thread().enable_all().build();
    runtime.unwrap().block_on(work)
}

#[test]
fn half_received_release_is_finished_while_its_window_is_full() {
    let manifest = manifest();
    let anchor: UtcInstant = manifest.release().anchor.start().into();
    // It has 84 hours and 85 blocks.
    let at = |hours: i64| anchor.shifted(hours * 3600).unwrap();
    assert!(is_worth(&manifest, 42, at(0)));
    assert!(!is_worth(&manifest, 43, at(0)));
    assert!(is_worth(&manifest, 1, at(12)));
    assert!(!is_worth(&manifest, 1, at(13)));
}

#[test]
fn block_counts_as_repeated_from_the_second_time() {
    let manifest = manifest();
    let mut effort = Effort::new(manifest.release().seq);
    effort.attempts = 2;
    let id = |block| BlockId {
        object: manifest.objects()[0].id,
        block,
    };
    for block in [0, 1, 1, 2, 1] {
        effort.note_block(id(block));
    }
    assert_eq!(effort.to_string(), "attempts 2, blocks sent again 2");
}

#[test]
fn delays_differ_but_not_much() {
    let delays: Vec<_> = (0..50).map(|_| with_jitter(FIRST_DELAY)).collect();
    let bounds = FIRST_DELAY.mul_f64(0.75)..=FIRST_DELAY;
    assert!(delays.iter().all(|delay| bounds.contains(delay)));
    assert!(delays.iter().any(|delay| *delay != delays[0]));
}

#[test]
fn body_keeps_the_allowed_speed() {
    block_on(async {
        // 128 KiB in 0.25 s, the next body has to wait for the first one.
        let pace = Pace::new(4 << 20);
        let bytes: Bytes = (0..128 * 1024).map(|n| n as u8).collect();
        let start = Instant::now();
        for _ in 0..2 {
            let received = pace.body(bytes.clone()).collect().await.unwrap();
            assert_eq!(received.to_bytes(), bytes);
        }
        // The last part goes at the beginning of its time.
        let passed = start.elapsed();
        assert!(passed > Duration::from_millis(440), "{passed:?}");
        assert!(passed < Duration::from_secs(5), "{passed:?}");
    });
}

#[test]
fn new_release_ends_the_wait() {
    let root = std::env::temp_dir().join(format!("valley-outbox-{}", std::process::id()));
    if root.exists() {
        fs::remove_dir_all(&root).unwrap();
    }
    fs::create_dir_all(&root).unwrap();
    let reader = ReleaseReader::new(&root);
    let short = Duration::from_millis(50);
    assert!(!block_on(wait_for_newer(&reader, None, short)));

    let release = manifest().release().clone();
    let now = release.generated;
    let expected = Expected {
        mode: release.mode,
        stream: release.stream,
        grid: release.grid,
    };
    let mut store = ReleaseStore::open(&root, expected, 120, 2).unwrap();
    let writer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        store.import(std::path::Path::new(RELEASE), now).unwrap();
    });
    assert!(block_on(wait_for_newer(
        &reader,
        None,
        Duration::from_secs(20)
    )));
    writer.join().unwrap();
    assert!(!block_on(wait_for_newer(&reader, Some(release.seq), short)));
    fs::remove_dir_all(&root).unwrap();
}

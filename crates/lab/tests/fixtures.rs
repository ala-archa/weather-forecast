// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use ala::domain::{Interval, Message, Reading, Timing};
use ala::ingest::{DecodeError, Decoder, DemoDecoder};
use lab::fixtures::{self, FixtureDecoder, Samples};

const SPEC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-rust-spec-v1.0"
);

fn installed(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fixtures-{test}"));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    assert_eq!(fixtures::install(Path::new(SPEC), &dir).unwrap(), 25);
    dir
}

#[test]
fn any_change_of_the_set_is_found() {
    let dir = installed("changes");
    fixtures::check(&dir).unwrap();
    // Still a valid document, only the checksum tells.
    for name in ["wis2.sample.json", "gfs071.idx", "ifs072.grib2"] {
        let file = dir.join(name);
        let good = fs::read(&file).unwrap();
        let mut bad = good.clone();
        bad.push(b'\n');
        fs::write(&file, bad).unwrap();
        let error = fixtures::check(&dir).unwrap_err().to_string();
        assert_eq!(error, format!("{name} is changed"));
        fs::remove_file(&file).unwrap();
        let error = fixtures::check(&dir).unwrap_err().to_string();
        assert!(error.contains(name) && error.contains("missing"), "{error}");
        fs::write(&file, good).unwrap();
    }
    fs::write(dir.join("extra"), b"").unwrap();
    assert!(fixtures::check(&dir).is_err());
}

fn point_total(samples: &Samples, file: &str) -> (Message, Interval, f64) {
    let sample = samples.iter().find(|sample| sample.file == file).unwrap();
    let messages = samples.decoder().decode(&sample.bytes).unwrap();
    let message = messages[0].clone();
    let Timing::Over(interval, _) = message.timing else {
        panic!("{file} is not an accumulation");
    };
    let value = *message.nodes.last().unwrap().value.usable().unwrap();
    (message, interval, value)
}

#[test]
fn reference_accumulations_give_known_precipitation() {
    let samples = Samples::open(&installed("precipitation")).unwrap();
    for (first, second, hours, expected) in [
        ("gfs071.grib2", "gfs072.grib2", 1, 0.3125),
        ("gefs069.grib2", "gefs072.grib2", 3, 0.3),
    ] {
        let (one, start, before) = point_total(&samples, first);
        let (two, end, after) = point_total(&samples, second);
        assert_eq!((one.run, start.start()), (two.run, end.start()));
        assert_eq!(end.duration_s() - start.duration_s(), hours * 3600);
        assert!((after - before - expected).abs() < 1e-9);
    }
}

type Mistake = fn(&mut Vec<Message>);

/// Decoder with one deliberate mistake.
struct Broken<'a>(FixtureDecoder<'a>, Mistake);

impl Decoder for Broken<'_> {
    fn decode(&self, bytes: &[u8]) -> Result<Vec<Message>, DecodeError> {
        let mut messages = self.0.decode(bytes)?;
        self.1(&mut messages);
        Ok(messages)
    }
}

#[test]
fn acceptance_test_finds_a_wrong_decoder() {
    let samples = Samples::open(&installed("decoder")).unwrap();
    assert_eq!(samples.check_decoder(&samples.decoder()).unwrap(), 7);
    let mistakes: [(&str, Mistake); 8] = [
        ("value", |m| m[0].nodes[0].value = Reading::Valid(1.0)),
        ("gap", |m| {
            m[0].nodes[0].value = Reading::Missing(ala::domain::Gap::Absent);
        }),
        ("place", |m| m[0].nodes[0].lat += 0.001),
        ("node", |m| m[0].nodes.truncate(1)),
        ("member", |m| m[0].member = Some(7)),
        ("time", |m| m[0].run = m[0].run.checked_add(3600).unwrap()),
        ("name", |m| m[0].variable = "x".to_owned()),
        ("count", |m| m.push(m[0].clone())),
    ];
    for (name, mistake) in mistakes {
        let broken = Broken(samples.decoder(), mistake);
        assert!(samples.check_decoder(&broken).is_err(), "{name}");
    }
}

#[test]
fn mocks_do_not_accept_each_other() {
    let samples = Samples::open(&installed("foreign")).unwrap();
    for sample in samples.iter() {
        assert!(DemoDecoder.decode(&sample.bytes).is_err());
        let mut changed = sample.bytes.clone();
        changed[100] ^= 1;
        assert!(samples.decoder().decode(&changed).is_err());
    }
    assert!(samples.decoder().decode(b"").is_err());
}

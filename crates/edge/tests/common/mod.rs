//! State directory of a hut node and the synthetic releases for it.
// Every test file uses only a part of it.
#![allow(dead_code)]

pub mod map;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ala::clock::LabClock;
use ala::domain::{Flags, Seq};
use ala::geo::Grid;
use ala::store::ReleaseReader;
use ala::wire::{Hour, HourField, Manifest, ObjectEntry, ObjectId, Packed, Static, StaticField};

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

pub struct Edge {
    pub dir: PathBuf,
}

impl Edge {
    pub fn new(test: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::create_dir_all(dir.join("state")).unwrap();
        for name in ["project", "edge", "lab"] {
            let text =
                fs::read_to_string(format!("{REPOSITORY}/config/weather-forecast-{name}.yaml"))
                    .unwrap();
            let text = text.replace("root: ../var/lab", "root: ../state");
            fs::write(
                dir.join(format!("config/weather-forecast-{name}.yaml")),
                text,
            )
            .unwrap();
        }
        let start = "2026-01-01T00:02:00Z".parse().unwrap();
        LabClock::create(dir.join("state/clock.json"), start).unwrap();
        Self { dir }
    }

    pub fn command(&self, release: &Path) -> Command {
        let mut command = self.on_stand("import");
        command.arg(release);
        command
    }

    /// The program with the configuration of this stand.
    pub fn on_stand(&self, subcommand: &str) -> Command {
        let config = self.dir.join("config");
        let mut command = Command::new(env!("CARGO_BIN_EXE_weather-forecast-edge"));
        command.args([subcommand, "--lab"]).args(
            ["lab", "project", "edge"]
                .map(|name| config.join(format!("weather-forecast-{name}.yaml"))),
        );
        command
    }

    pub fn import(&self, release: &Path) -> Output {
        self.command(release).output().unwrap()
    }

    pub fn root(&self) -> PathBuf {
        self.dir.join("state/edge")
    }

    /// Number of the active release after checking all of it.
    pub fn active(&self) -> Option<u64> {
        let release = ReleaseReader::new(self.root()).active().unwrap()?;
        release.verify().unwrap();
        Some(release.manifest().release().seq.get())
    }
}

pub fn fixtures() -> PathBuf {
    Path::new(REPOSITORY).join("doc/ala-archa-rust-spec-v1.0/fixtures")
}

/// The whole synthetic release, the same for all tests.
pub fn complete() -> &'static Path {
    lab::samples::release().unwrap()
}

/// The synthetic release under another number.
pub fn renumbered(dir: &Path, seq: u64) {
    let source = complete();
    fs::create_dir_all(dir).unwrap();
    let manifest = Manifest::parse(fs::read(source.join("manifest.json")).unwrap()).unwrap();
    for entry in manifest.objects() {
        let name = format!("{}.zst", entry.id);
        fs::copy(source.join(&name), dir.join(&name)).unwrap();
    }
    let mut draft = manifest.release().clone();
    draft.seq = Seq::try_from(seq).unwrap();
    let manifest = Manifest::build(draft, manifest.objects().to_vec()).unwrap();
    fs::write(dir.join("manifest.json"), manifest.body()).unwrap();
}

pub fn text(output: &Output) -> String {
    let (out, err) = (&output.stdout, &output.stderr);
    String::from_utf8_lossy(out).into_owned() + &String::from_utf8_lossy(err)
}

/// A release that carries its number in the temperature of every cell and hour.
pub fn marked(dir: &Path, seq: u64) {
    let source = fs::read(complete().join("manifest.json")).unwrap();
    let mut draft = Manifest::parse(source).unwrap().release().clone();
    draft.seq = Seq::try_from(seq).unwrap();
    let (mut terrain, mut hour) = (Static::missing(), Hour::missing());
    for cell in Grid::cells() {
        terrain
            .set(StaticField::Height, cell, Some(seq as f64))
            .unwrap();
        hour.set(HourField::T2, cell, Some(seq as f64)).unwrap();
        let flags = f64::from(Flags::SYNTHETIC.code());
        hour.set(HourField::Flags, cell, Some(flags)).unwrap();
    }
    let terrain = Packed::of_static(&terrain).unwrap();
    let hour = Packed::of_hour(0, &hour).unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("static.zst"), &terrain.bytes).unwrap();
    let mut entries = vec![terrain.entry];
    for offset in 0..72 {
        let id = ObjectId::hour(offset).unwrap();
        fs::write(dir.join(format!("{id}.zst")), &hour.bytes).unwrap();
        entries.push(ObjectEntry {
            id,
            ..hour.entry.clone()
        });
    }
    let manifest = Manifest::build(draft, entries).unwrap();
    fs::write(dir.join("manifest.json"), manifest.body()).unwrap();
}

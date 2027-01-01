//! The synthetic release as a directory, for the tests of every crate.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ala::domain::Sha256Digest;

use crate::Outcome;
use crate::synthetic::{Ground, Release};

const GEODATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../geo/data");

pub fn ground() -> Outcome<Ground> {
    let data = Path::new(GEODATA);
    Ground::read(
        &data.join("area7_dem.f32le"),
        &data.join("area7_glacier.u8"),
    )
}

/// Directory with the whole release, nobody may change it.
///
/// It is made once for a process and named by its contents, so that processes share it and
/// another version of the program makes another one.
pub fn release() -> Result<&'static Path, &'static str> {
    static DIR: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    let dir = DIR.get_or_init(|| make().map_err(|error| error.to_string()));
    dir.as_deref().map_err(String::as_str)
}

fn make() -> Outcome<PathBuf> {
    let release = Release::make(&ground()?)?;
    let digest = Sha256Digest::of(release.manifest.body()).to_string();
    let place = std::env::temp_dir().join("ala-synthetic");
    fs::create_dir_all(&place)?;
    let dir = place.join(digest.get(..16).unwrap_or_default());
    if !dir.is_dir() {
        let fresh = dir.with_extension(std::process::id().to_string());
        release.write(&fresh)?;
        // Another process may have been faster, its directory is the same.
        if fs::rename(&fresh, &dir).is_err() {
            fs::remove_dir_all(&fresh)?;
        }
    }
    Ok(dir)
}

use std::fs;
use std::path::Path;

use ala::clock::{Clock, LabClock};
use ala::domain::{UtcHour, UtcSecond};
use ala::store::{FileLock, free_bytes};

use lab::{Outcome, fixtures};

use crate::demo;
use crate::demo_models;
use crate::stand::Stand;
use crate::tools;

const MIN_FREE_BYTES: u64 = 2 << 30;
const PKI_SCRIPT: &str = include_str!("pki.sh");
/// Certificates live for two days of the stand time, whatever the host shows. They
/// begin a little earlier for tests that set the clock back.
const CERTIFICATES_LIFE_S: i64 = 48 * 3600;
const CERTIFICATES_START_S: i64 = 3600;
/// A stand should not lose them while in use.
const RENEW_BEFORE_S: i64 = 24 * 3600;
pub const CERTIFICATES: [&str; 2] = ["valley.pem", "edge.pem"];

/// Checks the host and creates everything that does not depend on the network.
/// State of the nodes is kept.
pub fn prepare(config: &Path, spec: &Path) -> Outcome<()> {
    tools::finish(&mut tools::isolated(&tools::find("true")?)?, "unshare")
        .map_err(|error| format!("unprivileged namespaces are not available: {error}"))?;

    let stand = Stand::open(config)?;
    let root = &stand.lab.root;
    for dir in [root, &stand.lab.logs_dir()] {
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let free = free_bytes(root)?;
    if free < MIN_FREE_BYTES {
        return Err(format!("{}: only {} MiB are free", root.display(), free >> 20).into());
    }

    // Certificates must not change under running nodes.
    let _lock = FileLock::acquire(&stand.lock_file())
        .map_err(|error| format!("stop the stand first: {error}"))?;
    let clock = LabClock::create(stand.lab.clock_file(), stand.lab.clock_utc)?;
    let now = clock.read()?.utc.second();
    if certificates_last(&stand.lab.pki_dir(), now, RENEW_BEFORE_S).is_err() {
        replace_dir(&stand.lab.pki_dir(), |fresh| {
            let mut create = tools::command("sh")?;
            create.args(["-c", PKI_SCRIPT, "pki.sh"]).arg(fresh).args([
                openssl_time(now, -CERTIFICATES_START_S)?,
                openssl_time(now, CERTIFICATES_LIFE_S)?,
            ]);
            tools::finish(&mut create, "pki.sh")
        })?;
        println!("test certificates created");
    }
    let samples = replace_dir(&stand.lab.fixtures_dir(), |fresh| {
        fs::create_dir(fresh)?;
        fixtures::install(spec, fresh)
    })?;
    println!("{samples} fixtures installed");
    let run = UtcHour::floor(stand.lab.clock_utc).checked_add(-demo::RUN_AGE_H)?;
    replace_dir(&stand.lab.inputs_dir(), |fresh| {
        fs::create_dir(fresh)?;
        demo::write_run(fresh, run)
    })?;
    println!("synthetic model run {run} created");
    let runs = replace_dir(&stand.lab.models_dir(), |fresh| {
        fs::create_dir(fresh)?;
        demo_models::write_runs(fresh, now, CERTIFICATES_LIFE_S)
    })?;
    println!("{runs} synthetic runs for the forecast created");
    println!("stand time {}", clock.read()?.utc.second());
    println!("prepared in {}", root.canonicalize()?.display());
    Ok(())
}

/// Checks that the certificates and their authority are valid now and stay so.
pub fn certificates_last(pki: &Path, now: UtcSecond, seconds: i64) -> Outcome<()> {
    for name in CERTIFICATES {
        for moment in [now.unix(), now.unix() + seconds] {
            let mut check = tools::command("openssl")?;
            check
                .args(["verify", "-attime", &moment.to_string(), "-CAfile"])
                .arg(pki.join("test-ca.pem"))
                .arg(pki.join(name));
            tools::finish(&mut check, "openssl")
                .map_err(|_| format!("test certificate {name} is missing or expires"))?;
        }
    }
    Ok(())
}

/// Writes a time as `YYYYMMDDHHMMSSZ`.
fn openssl_time(now: UtcSecond, shift_s: i64) -> Outcome<String> {
    let time = UtcSecond::from_unix(now.unix() + shift_s)?.to_string();
    Ok(time.replace(['-', ':', 'T'], ""))
}

/// Builds the new directory aside, so that a failure keeps the old one.
fn replace_dir<T>(dir: &Path, build: impl FnOnce(&Path) -> Outcome<T>) -> Outcome<T> {
    let fresh = dir.with_extension("new");
    remove_dir(&fresh)?;
    let result = build(&fresh)?;
    remove_dir(dir)?;
    fs::rename(&fresh, dir)?;
    Ok(result)
}

fn remove_dir(dir: &Path) -> Outcome<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {error}", dir.display()).into())
        }
        _ => Ok(()),
    }
}

use std::fs;
use std::path::Path;
use std::process::Command;

use ala::clock::{Clock, LabClock};
use ala::domain::UtcHour;
use ala::store::FileLock;

use lab::{Outcome, fixtures};

use crate::demo;
use crate::stand::Stand;
use crate::tools;

const MIN_FREE_BYTES: u64 = 2 << 30;
/// Certificates live for two days, a stand should not lose them while in use.
const RENEW_BEFORE_S: u32 = 24 * 3600;
pub const CERTIFICATES: [&str; 3] = ["test-ca.pem", "valley.pem", "edge.pem"];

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
    let space = rustix::fs::statvfs(root)?;
    let free = space.f_bavail.saturating_mul(space.f_frsize);
    if free < MIN_FREE_BYTES {
        return Err(format!("{}: only {} MiB are free", root.display(), free >> 20).into());
    }

    // Certificates must not change under running nodes.
    let _lock = FileLock::acquire(&stand.lock_file())
        .map_err(|error| format!("stop the stand first: {error}"))?;
    if certificates_last(&stand.lab.pki_dir(), RENEW_BEFORE_S).is_err() {
        let script = spec.join("lab/make-test-pki.sh");
        replace_dir(&stand.lab.pki_dir(), |fresh| {
            let mut create = Command::new(tools::find("sh")?);
            create.arg(&script).arg(fresh);
            tools::finish(&mut create, "make-test-pki.sh")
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
    let clock = LabClock::create(stand.lab.clock_file(), stand.lab.clock_utc)?;
    println!("stand time {}", clock.read()?.utc.second());
    println!("prepared in {}", root.canonicalize()?.display());
    Ok(())
}

/// Checks that the certificates exist and stay valid for the given time.
pub fn certificates_last(pki: &Path, seconds: u32) -> Outcome<()> {
    for name in CERTIFICATES {
        let mut check = tools::command("openssl")?;
        check
            .args(["x509", "-noout", "-checkend", &seconds.to_string(), "-in"])
            .arg(pki.join(name));
        tools::finish(&mut check, "openssl")
            .map_err(|_| format!("test certificate {name} is missing or expires"))?;
    }
    Ok(())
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

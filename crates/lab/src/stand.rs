//! Commands of the developer, run on the host.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ala::clock::{Clock, LabClock};
use ala::config::{LabSettings, load_edge_in_lab, load_lab, load_valley_in_lab};
use ala::node::READY;
use ala::store::{FileLock, LockError};

use crate::prepare::certificates_last;
use crate::tools;
use lab::Outcome;

/// Enough for a working session, `prepare` renews certificates earlier.
const CERTIFICATES_MIN_S: i64 = 3600;
/// Both nodes have 10 s inside of the stand.
const START_TIMEOUT: Duration = Duration::from_secs(25);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

/// Files of a stand, all configuration is already checked.
pub struct Stand {
    pub config: PathBuf,
    pub lab: LabSettings,
}

impl Stand {
    pub fn open(config: &Path) -> Outcome<Self> {
        let config = config
            .canonicalize()
            .map_err(|error| format!("{}: {error}", config.display()))?;
        let file = |name: &str| config.join(name);
        let (project, lab) = (
            file("weather-forecast-project.yaml"),
            file("weather-forecast-lab.yaml"),
        );
        load_valley_in_lab(&project, &file("weather-forecast-valley.yaml"), &lab)?;
        load_edge_in_lab(&project, &file("weather-forecast-edge.yaml"), &lab)?;
        let lab = load_lab(&project, &lab)?.node;
        Ok(Self { config, lab })
    }

    /// Held by the supervisor as long as the stand runs.
    pub fn lock_file(&self) -> PathBuf {
        self.lab.root.join("stand.lock")
    }

    /// Its presence asks the supervisor to stop.
    pub fn stop_file(&self) -> PathBuf {
        self.lab.root.join("stop")
    }

    /// Its presence keeps the valley server off.
    pub fn valley_off_file(&self) -> PathBuf {
        self.lab.root.join("valley.off")
    }

    pub fn log_file(&self, name: &str) -> Outcome<File> {
        let path = self.lab.logs_dir().join(format!("{name}.log"));
        OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&path)
            .map_err(|error| format!("{}: {error}", path.display()).into())
    }

    fn ensure_prepared(&self) -> Outcome<()> {
        if self.lab.clock_file().is_file() && self.lab.inputs_dir().is_dir() {
            Ok(())
        } else {
            Err("the stand is not prepared, run lab-prepare".into())
        }
    }

    fn is_running(&self) -> Outcome<bool> {
        match FileLock::acquire(&self.lock_file()) {
            Ok(_) => Ok(false),
            Err(LockError::Held(_)) => Ok(true),
            Err(error) => Err(error.into()),
        }
    }
}

pub fn up(config: &Path) -> Outcome<()> {
    let stand = Stand::open(config)?;
    stand.ensure_prepared()?;
    if stand.is_running()? {
        println!("the stand is already running");
        return Ok(());
    }
    let now = LabClock::open(stand.lab.clock_file()).read()?.utc.second();
    certificates_last(&stand.lab.pki_dir(), now, CERTIFICATES_MIN_S)
        .map_err(|error| format!("{error}, run lab-prepare"))?;

    let mut log = stand.log_file("stand")?;
    let log_start = log.seek(SeekFrom::End(0))?;
    let mut supervisor = tools::isolated(&std::env::current_exe()?)?
        .arg("supervise")
        .arg(&stand.config)
        .stdout(Stdio::piped())
        .stderr(log.try_clone()?)
        // Ctrl-C in the terminal must not reach the stand.
        .process_group(0)
        .spawn()?;
    if let Err(error) = wait_ready(&mut supervisor, START_TIMEOUT) {
        // Ends everything inside as well.
        supervisor.kill()?;
        supervisor.wait()?;
        let mut reason = String::new();
        log.seek(SeekFrom::Start(log_start))?;
        log.read_to_string(&mut reason)?;
        return Err(format!("the stand did not start, {error}\n{}", reason.trim()).into());
    }
    let link = &stand.lab.link;
    println!(
        "the stand is running, logs are in {}",
        stand.lab.logs_dir().canonicalize()?.display()
    );
    println!(
        "link: {} bit/s, RTT {} ms, breaks after {} blocks",
        link.rate_bps, link.rtt_ms, link.fail_after_blocks
    );
    Ok(())
}

/// Reads every sample where no network exists at all.
pub fn check_fixtures(config: &Path) -> Outcome<()> {
    let stand = Stand::open(config)?;
    stand.ensure_prepared()?;
    let status = tools::isolated(&std::env::current_exe()?)?
        .arg("check-fixtures")
        .arg(stand.lab.fixtures_dir())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err("fixtures did not pass".into())
    }
}

pub fn status(config: &Path) -> Outcome<()> {
    let stand = Stand::open(config)?;
    stand.ensure_prepared()?;
    let state = if stand.is_running()? {
        "running"
    } else {
        "stopped"
    };
    println!("{state}");
    println!(
        "stand time {}",
        LabClock::open(stand.lab.clock_file()).read()?.utc.second()
    );
    Ok(())
}

pub fn advance(config: &Path, seconds: u32) -> Outcome<()> {
    let stand = Stand::open(config)?;
    stand.ensure_prepared()?;
    let clock = LabClock::open(stand.lab.clock_file());
    clock.advance(seconds)?;
    println!("stand time {}", clock.read()?.utc.second());
    Ok(())
}

/// Breaks or restores the link between the nodes, also while they are stopped.
pub fn link(config: &Path, is_up: bool) -> Outcome<()> {
    let stand = Stand::open(config)?;
    stand.ensure_prepared()?;
    mark(&stand.lab.link_down_file(), !is_up)?;
    println!("the link is {}", if is_up { "up" } else { "down" });
    Ok(())
}

/// Switches the valley server off and on, the hut goes on working without it.
pub fn valley(config: &Path, is_on: bool) -> Outcome<()> {
    let stand = Stand::open(config)?;
    stand.ensure_prepared()?;
    mark(&stand.valley_off_file(), !is_on)?;
    let state = if is_on { "on" } else { "off" };
    println!("the valley server goes {state}");
    Ok(())
}

/// Creates an empty file or removes it.
fn mark(file: &Path, is_there: bool) -> Outcome<()> {
    if is_there {
        fs::write(file, b"")?;
    } else if file.exists() {
        fs::remove_file(file)?;
    }
    Ok(())
}

pub fn down(config: &Path) -> Outcome<()> {
    let stand = Stand::open(config)?;
    if !stand.lab.root.is_dir() || !stand.is_running()? {
        println!("the stand is not running");
        return Ok(());
    }
    fs::write(stand.stop_file(), b"")?;
    let deadline = Instant::now() + STOP_TIMEOUT;
    while stand.is_running()? {
        if Instant::now() > deadline {
            return Err("the stand does not stop, see its log".into());
        }
        thread::sleep(POLL);
    }
    println!("stopped, state and logs are kept");
    Ok(())
}

/// Waits until the process reports that it has started.
pub fn wait_ready(child: &mut Child, timeout: Duration) -> Outcome<()> {
    let stdout = child.stdout.take().ok_or("output is not captured")?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line);
        // The receiver may have given up already.
        let _ = sender.send(result.map(|_| line));
    });
    match receiver.recv_timeout(timeout) {
        Ok(Ok(line)) if line.trim_end() == READY => Ok(()),
        Ok(Ok(_)) => Err("it ended early".into()),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => Err(format!("no answer in {} s", timeout.as_secs()).into()),
    }
}

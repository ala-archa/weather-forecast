//! Hut node: observation journal, package receiver and map.

mod http;
mod map;
mod page;
mod series;
mod sync;
mod tls;

use std::convert::Infallible;
use std::error::Error;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ala::config::{ConfigError, EdgeSettings, Loaded, load_edge, load_edge_in_lab};
use ala::node::{Node, log};
use ala::store::{Installed, Journal, ReleaseStore};
use ala::wire::Expected;

const USAGE_ERROR: u8 = 2;
const JOURNAL_PERIOD: Duration = Duration::from_secs(3600);
/// Releases leave much more free, so they cannot push observations out.
const JOURNAL_MIN_FREE_BYTES: u64 = 64 << 20;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--version" => {
            println!(
                "{} {} (package schema {})",
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
                ala::PACKAGE_SCHEMA
            );
            ExitCode::SUCCESS
        }
        [command, project, node] if command == "check-config" => {
            check_config(Path::new(project), Path::new(node))
        }
        [command, lab_flag, lab, project, node] if command == "run" && lab_flag == "--lab" => {
            let config = load_edge_in_lab(Path::new(project), Path::new(node), Path::new(lab));
            run(config)
        }
        [command, lab_flag, lab, project, node] if command == "map" && lab_flag == "--lab" => {
            let config = load_edge_in_lab(Path::new(project), Path::new(node), Path::new(lab));
            finish(
                config
                    .map_err(Into::into)
                    .and_then(|config| map::run(&config)),
            )
        }
        [command, lab_flag, lab, project, node, release]
            if command == "import" && lab_flag == "--lab" =>
        {
            let config = load_edge_in_lab(Path::new(project), Path::new(node), Path::new(lab));
            import(config, Path::new(release))
        }
        [command, ..]
            if ["run", "map", "import"]
                .iter()
                .any(|known| command == known) =>
        {
            eprintln!("edge: only the test stand is supported yet, use --lab");
            ExitCode::from(USAGE_ERROR)
        }
        _ => {
            eprintln!("Usage: edge --version");
            eprintln!("       edge check-config <project.yaml> <edge.yaml>");
            eprintln!("       edge run --lab <lab.yaml> <project.yaml> <edge.yaml>");
            eprintln!("       edge map --lab <lab.yaml> <project.yaml> <edge.yaml>");
            eprintln!("       edge import --lab <lab.yaml> <project.yaml> <edge.yaml> <release>");
            ExitCode::from(USAGE_ERROR)
        }
    }
}

fn run(config: Result<Loaded<EdgeSettings>, ConfigError>) -> ExitCode {
    finish(config.map_err(Into::into).and_then(|config| serve(&config)))
}

/// A service never finishes by itself, only an error ends it.
fn finish(result: Result<Infallible, Box<dyn Error>>) -> ExitCode {
    let Err(error) = result;
    eprintln!("edge: {error}");
    ExitCode::FAILURE
}

/// Owns the state directory and answers to the valley server.
fn serve(config: &Loaded<EdgeSettings>) -> Result<Infallible, Box<dyn Error>> {
    let node = Node::start("edge", config)?;
    let mut store = open_store(config)?;
    match store.check_active() {
        Ok(active) => {
            if let Some(damage) = active.damage {
                log(
                    "edge",
                    format_args!("went back to an earlier release: {damage}"),
                );
            }
            match active.manifest {
                Some(manifest) => {
                    let release = manifest.release();
                    let (seq, anchor) = (release.seq, release.anchor);
                    log("edge", format_args!("release {seq} of {anchor} is active"));
                }
                None => log("edge", "there is no release yet"),
            }
        }
        // It must not stop the node, a new release may still come.
        Err(error) => log("edge", format_args!("active release is unusable: {error}")),
    }
    // Dropping the runtime would close the listener.
    let _sync = sync::start(config, store)?;
    let mut journal = open_journal(config);
    let mut done = Instant::now();
    node.run(|now, _| {
        if done.elapsed() < JOURNAL_PERIOD {
            return Ok(());
        }
        done = Instant::now();
        if journal.is_none() {
            journal = open_journal(config);
        }
        if let Some(open) = &mut journal
            && let Err(error) = open.clean(now, config.node.local.journal_days)
        {
            log("journal", format_args!("cannot be cleaned: {error}"));
            // It is checked when it is opened again.
            journal = None;
        }
        Ok(())
    })
}

/// A journal that cannot be opened must not take the map away from the hut.
fn open_journal(config: &Loaded<EdgeSettings>) -> Option<Journal> {
    match Journal::open(&config.node.root, JOURNAL_MIN_FREE_BYTES) {
        Ok((journal, damaged)) => {
            if let Some(path) = damaged {
                log(
                    "journal",
                    format_args!("damaged, moved to {}", path.display()),
                );
            }
            log("journal", format_args!("continues as {}", journal.epoch()));
            Some(journal)
        }
        Err(error) => {
            log(
                "journal",
                format_args!("observations are not kept: {error}"),
            );
            None
        }
    }
}

fn open_store(config: &Loaded<EdgeSettings>) -> Result<ReleaseStore, Box<dyn Error>> {
    let expected = Expected {
        mode: config.node.mode,
        stream: config.node.stream.clone(),
        grid: config.project.area.grid(),
    };
    let clock_error_s = config.project.clock.clock_error_s;
    let keep = config.node.map.active_previous_count;
    Ok(ReleaseStore::open(
        &config.node.root,
        expected,
        clock_error_s,
        keep,
    )?)
}

fn import(config: Result<Loaded<EdgeSettings>, ConfigError>, release: &Path) -> ExitCode {
    let result = config
        .map_err(Into::into)
        .and_then(|config| import_release(&config, release));
    match result {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("edge: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Installs a release from a directory, as long as none can be received.
fn import_release(config: &Loaded<EdgeSettings>, release: &Path) -> Result<String, Box<dyn Error>> {
    let mut node = Node::start("edge", config)?;
    let mut store = open_store(config)?;
    let (seq, installed) = store.import(release, node.now()?)?;
    Ok(match installed {
        Installed::New => format!("release {seq} is active"),
        Installed::Unchanged => format!("release {seq} is already active"),
    })
}

fn check_config(project: &Path, node: &Path) -> ExitCode {
    match load_edge(project, node) {
        Ok(config) => {
            println!("mode {}", config.node.mode);
            println!("stream {}", config.node.stream);
            if let Ok(Some(cell)) = config.project.station_cell() {
                println!("station cell [{}, {}]", cell.row(), cell.col());
            }
            println!("project sha256 {}", config.project_digest);
            println!("edge sha256 {}", config.node_digest);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

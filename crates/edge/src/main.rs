//! Hut node: observation journal, package receiver and map.

mod basemap;
mod http;
mod map;
mod observe;
mod page;
mod place;
mod series;
mod sync;
mod tls;

use std::convert::Infallible;
use std::error::Error;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use ala::config::{ConfigError, EdgeSettings, Loaded, NodeSettings, load_edge, load_edge_in_lab};
use ala::domain::Mode;
use ala::node::{Node, SharedClock, log};
use ala::store::{Installed, ReleaseStore};
use ala::wire::Expected;

use crate::basemap::Basemap;

const USAGE_ERROR: u8 = 2;

type Service = fn(&Loaded<EdgeSettings>) -> Result<Infallible, Box<dyn Error>>;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--version" => {
            println!(
                "{} {} (package schema {})",
                env!("CARGO_BIN_NAME"),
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
            run(config, serve)
        }
        [command, project, node] if command == "run" => {
            run(load_edge(Path::new(project), Path::new(node)), serve)
        }
        [command, lab_flag, lab, project, node] if command == "map" && lab_flag == "--lab" => {
            let config = load_edge_in_lab(Path::new(project), Path::new(node), Path::new(lab));
            run(config, map::run)
        }
        [command, project, node] if command == "map" => {
            run(load_edge(Path::new(project), Path::new(node)), map::run)
        }
        [command, lab_flag, lab, project, node, release]
            if command == "import" && lab_flag == "--lab" =>
        {
            let config = load_edge_in_lab(Path::new(project), Path::new(node), Path::new(lab));
            import(config, Path::new(release))
        }
        [command, _, _, _] if command == "import" => {
            eprintln!("edge: import works only on the test stand, use --lab");
            ExitCode::from(USAGE_ERROR)
        }
        _ => {
            eprintln!("Usage: weather-forecast-edge --version");
            eprintln!("       weather-forecast-edge check-config <project.yaml> <edge.yaml>");
            eprintln!(
                "       weather-forecast-edge run [--lab <lab.yaml>] <project.yaml> <edge.yaml>"
            );
            eprintln!(
                "       weather-forecast-edge map [--lab <lab.yaml>] <project.yaml> <edge.yaml>"
            );
            eprintln!(
                "       weather-forecast-edge import --lab <lab.yaml> <project.yaml> <edge.yaml> <release>"
            );
            ExitCode::from(USAGE_ERROR)
        }
    }
}

/// A service never finishes by itself, only an error ends it.
fn run(config: Result<Loaded<EdgeSettings>, ConfigError>, service: Service) -> ExitCode {
    let Err(error) = config
        .map_err(Into::into)
        .and_then(|config| check_ready(&config).and_then(|()| service(&config)));
    eprintln!("edge: {error}");
    ExitCode::FAILURE
}

/// Refuses settings that are correct but promise what the node does not do yet.
fn check_ready(config: &Loaded<EdgeSettings>) -> Result<(), Box<dyn Error>> {
    if config.node.mode == Mode::Operational {
        // No setting alone may put a forecast that nobody has accepted in front of people.
        return Err("operational mode needs the acceptance of the product, use shadow".into());
    }
    Ok(())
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
    let clock = SharedClock::open(config)?;
    let journal = observe::start(config, Arc::clone(&clock))?;
    observe::camera::start(config, Arc::clone(&clock))?;
    let _sync = sync::start(config, store, clock, journal)?;
    node.run(|_, _| Ok(()))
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
        &config.node.channel_root(),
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
            if config.node.state_stream != config.node.stream {
                println!("state_stream {}", config.node.state_stream);
            }
            if let Ok(Some(cell)) = config.project.station_cell() {
                println!("station cell [{}, {}]", cell.row(), cell.col());
            }
            println!("project sha256 {}", config.project_digest);
            println!("edge sha256 {}", config.node_digest);
            // Only the map suffers from a wrong one, so the settings are accepted.
            match Basemap::open(&config) {
                Ok(_) => println!("background fits the area"),
                Err(error) => println!("WARNING: the map has no background: {error}"),
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

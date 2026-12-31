//! Hut node: observation journal, package receiver and map.

mod clock;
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

use ala::config::{ConfigError, EdgeSettings, Loaded, load_edge, load_edge_in_lab};
use ala::node::{Node, log};
use ala::store::{Installed, ReleaseStore, read_bounded};
use ala::wire::{Expected, MANIFEST_MAX_BYTES, Manifest, OBJECT_MAX_BYTES};

const USAGE_ERROR: u8 = 2;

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
    let path = release.join("manifest.json");
    let body = read_bounded(&path, MANIFEST_MAX_BYTES as u64)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let manifest = Manifest::parse(body)?;
    let seq = manifest.release().seq;
    let mut node = Node::start("edge", config)?;
    let mut store = open_store(config)?;
    let installed = store.install(manifest, node.now()?, |entry| {
        let path = release.join(format!("{}.zst", entry.id));
        read_bounded(&path, u64::from(OBJECT_MAX_BYTES))
    })?;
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

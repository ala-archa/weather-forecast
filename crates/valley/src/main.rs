//! Valley server: ingest, forecast and delivery.

mod demo_inputs;

use std::convert::Infallible;
use std::error::Error;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use ala::config::{ConfigError, Loaded, ValleySettings, load_valley, load_valley_in_lab};
use ala::node::{Node, log};
use ala::store::{Ledger, SnapshotStore};

use crate::demo_inputs::DemoInputs;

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
            let config = load_valley_in_lab(Path::new(project), Path::new(node), Path::new(lab));
            run(config)
        }
        [command, ..] if command == "run" => {
            eprintln!("valley: only the test stand is supported yet, use run --lab");
            ExitCode::from(USAGE_ERROR)
        }
        _ => {
            eprintln!("Usage: valley --version");
            eprintln!("       valley check-config <project.yaml> <valley.yaml>");
            eprintln!("       valley run --lab <lab.yaml> <project.yaml> <valley.yaml>");
            ExitCode::from(USAGE_ERROR)
        }
    }
}

fn run(config: Result<Loaded<ValleySettings>, ConfigError>) -> ExitCode {
    // A node never finishes by itself, only an error ends it.
    let Err(error) = config.map_err(Into::into).and_then(|config| serve(&config));
    eprintln!("valley: {error}");
    ExitCode::FAILURE
}

/// Closes every hour with a snapshot of its inputs.
fn serve(config: &Loaded<ValleySettings>) -> Result<Infallible, Box<dyn Error>> {
    let node = Node::start("valley", config)?;
    let store = SnapshotStore::open(&config.node.root, config.node.mode)?;
    store.put_object(&config.project_bytes)?;
    let mut ledger = Ledger::new(config.node.mode);
    if let Some(cutoff) = store.last_cutoff()? {
        ledger.restore_cutoff(cutoff);
    }
    let mut inputs = config
        .lab
        .as_ref()
        .map(|lab| DemoInputs::new(&lab.inputs_dir));
    node.run(|now, clock| {
        if let Some(cutoff) = ledger.advance(now) {
            let snapshot = ledger.snapshot(cutoff, config.snapshot_context())?;
            store.save(&snapshot)?;
            let count = snapshot.inputs.len();
            log(
                "valley",
                format_args!("cutoff {cutoff} closed, {count} inputs"),
            );
        }
        if let Some(inputs) = &mut inputs {
            inputs.receive(clock, &store, &mut ledger)?;
        }
        Ok(())
    })
}

fn check_config(project: &Path, node: &Path) -> ExitCode {
    match load_valley(project, node) {
        Ok(config) => {
            println!("mode {}", config.node.mode);
            println!("stream {}", config.node.stream);
            if let Ok(Some(cell)) = config.project.station_cell() {
                println!("station cell [{}, {}]", cell.row(), cell.col());
            }
            println!("project sha256 {}", config.project_digest);
            println!("valley sha256 {}", config.node_digest);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

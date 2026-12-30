//! Hut node: observation journal, package receiver and map.

use std::convert::Infallible;
use std::error::Error;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use ala::config::{ConfigError, EdgeSettings, Loaded, load_edge, load_edge_in_lab};
use ala::node::Node;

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
        [command, ..] if command == "run" => {
            eprintln!("edge: only the test stand is supported yet, use run --lab");
            ExitCode::from(USAGE_ERROR)
        }
        _ => {
            eprintln!("Usage: edge --version");
            eprintln!("       edge check-config <project.yaml> <edge.yaml>");
            eprintln!("       edge run --lab <lab.yaml> <project.yaml> <edge.yaml>");
            ExitCode::from(USAGE_ERROR)
        }
    }
}

fn run(config: Result<Loaded<EdgeSettings>, ConfigError>) -> ExitCode {
    // A node never finishes by itself, only an error ends it.
    let Err(error) = config.map_err(Into::into).and_then(|config| serve(&config));
    eprintln!("edge: {error}");
    ExitCode::FAILURE
}

/// Keeps its state directory and watches the clock, there are no listeners yet.
fn serve(config: &Loaded<EdgeSettings>) -> Result<Infallible, Box<dyn Error>> {
    Node::start("edge", config)?.run(|_, _| Ok(()))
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

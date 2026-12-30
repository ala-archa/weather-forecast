//! Valley server: ingest, forecast and delivery.

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use ala::config::load_valley;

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
        _ => {
            eprintln!("Usage: valley --version");
            eprintln!("       valley check-config <project.yaml> <valley.yaml>");
            ExitCode::from(USAGE_ERROR)
        }
    }
}

fn check_config(project: &Path, node: &Path) -> ExitCode {
    match load_valley(project, node) {
        Ok(config) => {
            println!("mode {}", config.node.mode);
            println!("stream {}", config.node.stream);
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

//! Hut node: observation journal, package receiver and map.

use std::process::ExitCode;

const USAGE_ERROR: u8 = 2;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--version" {
        println!(
            "{} {} (package schema {})",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
            ala::PACKAGE_SCHEMA
        );
        return ExitCode::SUCCESS;
    }
    eprintln!("Usage: {} --version", env!("CARGO_PKG_NAME"));
    ExitCode::from(USAGE_ERROR)
}

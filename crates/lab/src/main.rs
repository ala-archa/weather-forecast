//! Isolated test stand that runs the real nodes without access to any network.

mod prepare;
mod probe;
mod stand;
mod supervise;
mod tools;

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;

/// Any failure of the stand ends in a message for the developer.
type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const USAGE_ERROR: u8 = 2;
const USAGE: &str = "\
Usage: lab prepare <config-dir> <make-test-pki.sh>
       lab up <config-dir>
       lab status <config-dir>
       lab advance <config-dir> <seconds>
       lab down <config-dir>";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let Some(outcome) = dispatch(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(USAGE_ERROR);
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lab: {error}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(args: &[OsString]) -> Option<Outcome<()>> {
    let (command, rest) = args.split_first()?;
    Some(match (command.to_str()?, rest) {
        ("prepare", [config, script]) => prepare::prepare(Path::new(config), Path::new(script)),
        ("up", [config]) => stand::up(Path::new(config)),
        ("status", [config]) => stand::status(Path::new(config)),
        ("advance", [config, seconds]) => {
            stand::advance(Path::new(config), seconds.to_str()?.parse().ok()?)
        }
        ("down", [config]) => stand::down(Path::new(config)),
        // Internal commands, started inside of the isolated namespaces.
        ("supervise", [config]) => supervise::supervise(Path::new(config)),
        ("probe", [peer, forbidden @ ..]) => {
            let forbidden: Option<Vec<SocketAddr>> = forbidden
                .iter()
                .map(|address| address.to_str()?.parse().ok())
                .collect();
            probe::probe(peer.to_str()?.parse().ok()?, &forbidden?)
        }
        _ => return None,
    })
}

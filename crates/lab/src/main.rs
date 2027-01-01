//! Isolated test stand that runs the real nodes without access to any network.

mod demo;
mod demo_models;
mod fetch;
mod prepare;
mod probe;
mod relay;
mod stand;
mod station;
mod supervise;
mod tools;

use std::ffi::{OsStr, OsString};
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;

use lab::Outcome;
use lab::fixtures;
use lab::synthetic::{Ground, Release};

const USAGE_ERROR: u8 = 2;
const USAGE: &str = "\
Usage: weather-forecast-lab prepare <config-dir> <spec-dir>
       weather-forecast-lab fixtures <config-dir>
       weather-forecast-lab up <config-dir>
       weather-forecast-lab status <config-dir>
       weather-forecast-lab advance <config-dir> <seconds>
       weather-forecast-lab link <config-dir> <up|down>
       weather-forecast-lab valley <config-dir> <on|off>
       weather-forecast-lab down <config-dir>
       weather-forecast-lab release <config-dir> <new-dir>";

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
        ("prepare", [config, spec]) => prepare::prepare(Path::new(config), Path::new(spec)),
        ("fixtures", [config]) => stand::check_fixtures(Path::new(config)),
        ("up", [config]) => stand::up(Path::new(config)),
        ("status", [config]) => stand::status(Path::new(config)),
        ("advance", [config, seconds]) => {
            stand::advance(Path::new(config), seconds.to_str()?.parse().ok()?)
        }
        ("link", [config, state]) => stand::link(Path::new(config), choice(state, ["down", "up"])?),
        ("valley", [config, state]) => {
            stand::valley(Path::new(config), choice(state, ["off", "on"])?)
        }
        ("down", [config]) => stand::down(Path::new(config)),
        // The synthetic release, to be imported or measured.
        ("release", [config, dir]) => release(Path::new(config), Path::new(dir)),
        // Internal commands, started inside of the isolated namespaces.
        ("check-fixtures", [dir]) => fixtures::check(Path::new(dir)),
        ("supervise", [config]) => supervise::supervise(Path::new(config)),
        ("relay", [flag, lab, project, _]) if flag == "--lab" => {
            relay::relay(Path::new(lab), Path::new(project)).map(|never| match never {})
        }
        ("station", [flag, lab, project, edge]) if flag == "--lab" => {
            station::station(Path::new(lab), Path::new(project), Path::new(edge))
                .map(|never| match never {})
        }
        ("fetch", [address, path]) => fetch::fetch(address.to_str()?.parse().ok()?, path.to_str()?),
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

/// Writes a whole synthetic release for the ground of the stand.
fn release(config: &Path, dir: &Path) -> Outcome<()> {
    let lab = stand::Stand::open(config)?.lab;
    Release::make(&Ground::read(&lab.terrain, &lab.ice)?)?.write(dir)?;
    println!("synthetic release written to {}", dir.display());
    Ok(())
}

/// Which of two words it is, the second one means yes.
fn choice(word: &OsStr, words: [&str; 2]) -> Option<bool> {
    Some(words.iter().position(|one| word == *one)? == 1)
}

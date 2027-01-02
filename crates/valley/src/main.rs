//! Valley server: ingest, forecast and delivery.

mod candidates;
mod courier;
mod demo_inputs;
mod demo_models;
mod diary;
mod download;
mod fetch;
mod geodata;
mod hut;
mod isoc;
mod nwp;
mod outings;
mod pace;
mod release;
mod replay;
mod room;
mod satellite;
mod schedule;
mod stations;
mod train;
mod wis2;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use ala::config::{
    ConfigError, EvalMode, Loaded, NodeSettings, ValleySettings, WindowEval, load_temp_eval,
    load_valley, load_valley_in_lab, load_window_eval,
};
use ala::domain::{Mode, Sha256Digest};
use ala::ingest::isoc::ISOC;
use ala::ingest::wis2::WIS2;
use ala::node::{Node, log};
use ala::store::{
    Archive, Catalog, Event, Granule, Installed, Ledger, ReleaseReader, ReleaseStore, Scene,
    Scenes, SnapshotStore, Stations, is_disk_full,
};
use ala::wire::Expected;

use crate::demo_inputs::DemoInputs;
use crate::diary::Diary;
use crate::hut::Composition;
use crate::release::hourly;
use crate::room::Room;

const USAGE_ERROR: u8 = 2;
/// Releases that wait for the delivery, below the state directory.
const OUTBOX: &str = "outbox";
/// The last release and those that the hut may still be receiving.
const OUTBOX_KEEP: u32 = 3;
/// What the program was built from, `tools/package.sh` tells it.
const SOURCES: &str = match option_env!("ALA_SOURCES") {
    Some(sources) => sources,
    None => "unknown",
};

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--version" => {
            println!(
                "{} {} (package schema {}, sources {SOURCES})",
                env!("CARGO_BIN_NAME"),
                env!("CARGO_PKG_VERSION"),
                ala::PACKAGE_SCHEMA
            );
            ExitCode::SUCCESS
        }
        [command, project, node] if command == "check-config" => {
            check_config(Path::new(project), Path::new(node))
        }
        [command, project, node, dir] if command == "check-geodata" => {
            check_geodata(Path::new(project), Path::new(node), Path::new(dir))
        }
        [command, project, node, dir, tiles, new_dir] if command == "prepare-terrain" => {
            prepare_terrain(
                load_valley(Path::new(project), Path::new(node)),
                [dir, tiles, new_dir].map(Path::new),
            )
        }
        [command, project, node, dir, cutoff, new_dir] if command == "forecast" => {
            release::forecast(
                load_valley(Path::new(project), Path::new(node)),
                (Path::new(dir), cutoff, Path::new(new_dir)),
            )
        }
        [command, options @ ..] if command == "run" => {
            let (lab, options) = of_stand(options);
            let [project, node, options @ ..] = options else {
                return usage();
            };
            let Some(experiments) = Experiments::parse(options) else {
                return usage();
            };
            run(load(lab, project, node), &experiments)
        }
        [command, lab_flag, lab, project, node, release]
            if command == "import" && lab_flag == "--lab" =>
        {
            let config = load_valley_in_lab(Path::new(project), Path::new(node), Path::new(lab));
            import(config, Path::new(release))
        }
        [command, project, node, source, window @ ..]
            if command == "fetch" && (source == ISOC || source == WIS2) =>
        {
            let window = match window {
                [] => None,
                [from, to] => Some((from.as_os_str(), to.as_os_str())),
                _ => return usage(),
            };
            let config = load_valley(Path::new(project), Path::new(node));
            if source == ISOC {
                stations::fetch(config, window, isoc::Panel::new(isoc::HOST), isoc::summary)
            } else {
                let chosen = config.as_ref().ok();
                let chosen = chosen.and_then(|one| one.node.sources.wis2_stations.as_deref());
                let asked = wis2::stations(chosen);
                let node = wis2::Node::new(wis2::HOST, asked.clone());
                stations::fetch(config, window, node, |known, _| {
                    wis2::summary(&asked, known)
                })
            }
        }
        [command, project, node, source, run] if command == "fetch" => fetch::fetch(
            load_valley(Path::new(project), Path::new(node)),
            source,
            run,
        ),
        [command, project, node, host] if command == "allow" => {
            fetch::allow(load_valley(Path::new(project), Path::new(node)), host)
        }
        [command, options @ ..] if command == "replay" => {
            let (lab, options) = of_stand(options);
            let [project, node, kind, from, to, as_of, dir] = options else {
                return usage();
            };
            replay::replay(
                load(lab, project, node),
                kind,
                [from, to, as_of],
                Path::new(dir),
            )
        }
        [command, options @ ..] if command == "outings" => {
            let (lab, options) = of_stand(options);
            let [project, node, settings, from, to, as_of, dir] = options else {
                return usage();
            };
            outings::report(
                load(lab, project, node),
                load_window_eval(Path::new(settings)),
                [from, to, as_of],
                Path::new(dir),
            )
        }
        [command, project, node, settings, step @ ..] if command == "rain-trial" => {
            let Some(step) = outings::Step::parse(step) else {
                return usage();
            };
            outings::rain_trial(
                load_valley(Path::new(project), Path::new(node)),
                load_window_eval(Path::new(settings)),
                step,
            )
        }
        [command, project, node, variant, from, until] if command == "train" => train::train(
            load_valley(Path::new(project), Path::new(node)),
            variant,
            [from, until],
        ),
        [command, project, node, action @ ..] if command == "model" => {
            let Some(action) = train::Action::parse(action) else {
                return usage();
            };
            train::change(load_valley(Path::new(project), Path::new(node)), action)
        }
        [command, ..] if command == "import" => {
            eprintln!("valley: only the test stand is supported yet, use import --lab");
            ExitCode::from(USAGE_ERROR)
        }
        _ => usage(),
    }
}

/// Splits off the profile of the test stand.
fn of_stand(options: &[OsString]) -> (Option<&Path>, &[OsString]) {
    match options {
        [flag, lab, rest @ ..] if flag == "--lab" => (Some(Path::new(lab)), rest),
        _ => (None, options),
    }
}

fn load(
    lab: Option<&Path>,
    project: &OsStr,
    node: &OsStr,
) -> Result<Loaded<ValleySettings>, ConfigError> {
    let (project, node) = (Path::new(project), Path::new(node));
    match lab {
        Some(lab) => load_valley_in_lab(project, node, lab),
        None => load_valley(project, node),
    }
}

fn usage() -> ExitCode {
    eprintln!("Usage: weather-forecast-valley --version");
    eprintln!("       weather-forecast-valley check-config <project.yaml> <valley.yaml>");
    eprintln!(
        "       weather-forecast-valley check-geodata <project.yaml> <valley.yaml> <directory>"
    );
    eprintln!(
        "       weather-forecast-valley prepare-terrain <project.yaml> <valley.yaml> <directory> \
         <directory of HMA> <new directory>"
    );
    eprintln!(
        "       weather-forecast-valley forecast <project.yaml> <valley.yaml> <directory of geodata> <cutoff> \
         <new directory>"
    );
    eprintln!(
        "       weather-forecast-valley fetch <project.yaml> <valley.yaml> <source> <start of the run>"
    );
    eprintln!(
        "       weather-forecast-valley fetch <project.yaml> <valley.yaml> isoc|wis2 [<from> <to>]"
    );
    eprintln!(
        "       weather-forecast-valley fetch <project.yaml> <valley.yaml> sentinel2|viirs <first time>"
    );
    eprintln!("       weather-forecast-valley allow <project.yaml> <valley.yaml> <host>");
    eprintln!(
        "       weather-forecast-valley run [--lab <lab.yaml>] <project.yaml> <valley.yaml> \
         [--temp-eval <temp-eval.yaml>] [--window-eval <window-eval.yaml>]"
    );
    eprintln!(
        "       weather-forecast-valley replay [--lab <lab.yaml>] <project.yaml> <valley.yaml> \
         operational|simulated <first cutoff> <last cutoff> <as of> <new directory>"
    );
    eprintln!(
        "       weather-forecast-valley outings [--lab <lab.yaml>] <project.yaml> <valley.yaml> \
         <window-eval.yaml> <first evening> <last evening> <as of> <new directory>"
    );
    eprintln!(
        "       weather-forecast-valley rain-trial <project.yaml> <valley.yaml> <window-eval.yaml> \
         register <name> <days ahead> <hours> <first evening> <last evening> \
         <first evening of the test> <last one> <new file>|run <file> <new directory>"
    );
    eprintln!(
        "       weather-forecast-valley train <project.yaml> <valley.yaml> <composition> <first cutoff> \
         <end of the training>"
    );
    eprintln!(
        "       weather-forecast-valley model <project.yaml> <valley.yaml> show|back|choose <sha256>|judge <sha256> <until>"
    );
    eprintln!(
        "       weather-forecast-valley import --lab <lab.yaml> <project.yaml> <valley.yaml> <release>"
    );
    ExitCode::from(USAGE_ERROR)
}

/// Files of the experiments. They are independent of each other and of the server:
/// no mistake in them may stop it.
#[derive(Default)]
struct Experiments<'a> {
    temperature: Option<&'a Path>,
    window: Option<&'a Path>,
}

/// What the experiments that are on need.
struct Enabled {
    /// Name of the temperature evaluation.
    temperature: Option<String>,
    /// Settings of the window evaluation.
    window: Option<(WindowEval, Sha256Digest)>,
}

impl<'a> Experiments<'a> {
    fn parse(options: &'a [OsString]) -> Option<Self> {
        let mut found = Self::default();
        for option in options.chunks(2) {
            let [flag, file] = option else { return None };
            let place = match flag.to_str() {
                Some("--temp-eval") => &mut found.temperature,
                Some("--window-eval") => &mut found.window,
                _ => return None,
            };
            if place.replace(Path::new(file)).is_some() {
                return None;
            }
        }
        Some(found)
    }

    /// Reports the states. Returns those that are on.
    fn report(&self) -> Enabled {
        let (mut temperature, mut enabled) = (None, None);
        if let Some(file) = self.temperature {
            let state = load_temp_eval(file).map(|one| (one.mode, one.experiment_id));
            if let Ok((EvalMode::Shadow, name)) = &state {
                temperature = Some(name.clone());
            }
            report_experiment("temperature evaluation", state);
        }
        if let Some(file) = self.window {
            let state = load_window_eval(file).map(|(one, digest)| {
                let state = (
                    one.mode,
                    format!(
                        "{}, events {}, settings {digest}",
                        one.experiment_id,
                        outings::events_of(one.experiment.limits())
                    ),
                );
                enabled = (one.mode == EvalMode::Shadow).then_some((one, digest));
                state
            });
            report_experiment("window evaluation", state);
        }
        Enabled {
            temperature,
            window: enabled,
        }
    }
}

fn report_experiment(what: &str, state: Result<(EvalMode, String), ConfigError>) {
    let state = match state {
        Ok((EvalMode::Off, _)) => "off".to_owned(),
        Ok((EvalMode::Shadow, name)) => format!("in shadow, experiment {name}"),
        Err(error) => format!("off: {error}"),
    };
    log("valley", format_args!("{what} is {state}"));
}

fn run(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    experiments: &Experiments<'_>,
) -> ExitCode {
    // A node never finishes by itself, only an error ends it.
    let Err(error) = config.map_err(Into::into).and_then(|config| {
        let enabled = experiments.report();
        serve(&config, enabled)
    });
    eprintln!("valley: {error}");
    ExitCode::FAILURE
}

/// Hands a ready release over to the delivery, the node must be stopped.
fn import(config: Result<Loaded<ValleySettings>, ConfigError>, release: &Path) -> ExitCode {
    let imported = config.map_err(Into::into).and_then(|config| {
        let mut node = Node::start("valley", &config)?;
        let mut outbox = open_outbox(&config)?;
        let now = node.now()?;
        let imported = outbox.import(release, now)?;
        // A repeated import writes down what an interrupted one could not.
        let ready = ReleaseReader::new(outbox_of(&config.node));
        if let Ok(Some(active)) = ready.active() {
            Diary::open(&config.node.root).note_release(active.manifest(), now);
        }
        Ok::<_, Box<dyn Error>>(imported)
    });
    match imported {
        Ok((seq, Installed::New)) => println!("release {seq} waits for the delivery"),
        Ok((seq, Installed::Unchanged)) => println!("release {seq} is already there"),
        Err(error) => {
            eprintln!("valley: {error}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// Where the releases of the present stream wait for the delivery.
fn outbox_of(node: &ValleySettings) -> PathBuf {
    node.channel_root().join(OUTBOX)
}

fn open_outbox(config: &Loaded<ValleySettings>) -> Result<ReleaseStore, Box<dyn Error>> {
    let expected = Expected {
        mode: config.node.mode,
        stream: config.node.stream.clone(),
        grid: config.project.area.grid(),
    };
    let clock_error_s = config.project.clock.clock_error_s;
    Ok(ReleaseStore::open(
        &outbox_of(&config.node),
        expected,
        clock_error_s,
        OUTBOX_KEEP,
    )?)
}

/// Closes every hour with a snapshot of its inputs.
fn serve(config: &Loaded<ValleySettings>, enabled: Enabled) -> Result<Infallible, Box<dyn Error>> {
    if config.node.mode == Mode::Operational {
        // No setting alone may put a forecast that nobody has accepted in front of people.
        return Err("operational mode needs the acceptance of the product, use shadow".into());
    }
    let node = Node::start("valley", config)?;
    log(
        "valley",
        format_args!("version {}, sources {SOURCES}", env!("CARGO_PKG_VERSION")),
    );
    let store = SnapshotStore::open(&config.node.root, config.node.mode)?;
    store.put_object(&config.project_bytes)?;
    let mut ledger = Ledger::new(config.node.mode);
    if let Some(cutoff) = store.last_cutoff()? {
        ledger.restore_cutoff(cutoff);
    }
    let mut outbox = open_outbox(config)?;
    // A damaged release must not stop the server, the next one may still come.
    if let Err(error) = outbox.check_active() {
        log(
            "valley",
            format_args!("the last release is unusable: {error}"),
        );
    }
    let open_archive = || Archive::open(&config.node.root, config.node.state_stream.clone());
    let archive = open_archive()?;
    let catalog = Catalog::open(&config.node.root, config.node.mode)?;
    let stations = Stations::open(&config.node.root, config.node.mode)?;
    let scenes = Scenes::<Scene>::open(&config.node.root, config.node.mode)?;
    let granules = Scenes::<Granule>::open(&config.node.root, config.node.mode)?;
    if let Some(cutoff) = store.last_cutoff()? {
        archive.close(cutoff)?;
        catalog.close(cutoff)?;
        stations.close(cutoff)?;
        scenes.close(cutoff)?;
        granules.close(cutoff)?;
    }
    let mut diary = Diary::open(&config.node.root);
    let mut last_cutoff = store.last_cutoff()?;
    // The server may have stopped between the snapshot and its event.
    let mut unsure = last_cutoff.and_then(|cutoff| {
        match store.load(cutoff).and_then(|last| store.save(&last)) {
            Ok(snapshot) => Some(Event::Closed { cutoff, snapshot }),
            // It is of no use for the reports, but stops nothing else.
            Err(error) => {
                log("events", format_args!("the last snapshot: {error}"));
                None
            }
        }
    });
    // Without the forecast of the last hour a restart calculates it, and its own time
    // tells that it is late.
    let mut due = match &unsure {
        Some(Event::Closed { cutoff, snapshot }) => Some((*cutoff, *snapshot)),
        _ => None,
    };
    let high_water = Arc::new(AtomicU64::new(0));
    let mut releases = Some(hourly::start(config, outbox, Arc::clone(&high_water))?);
    courier::start(
        config,
        outbox_of(&config.node),
        open_archive()?,
        Diary::open(&config.node.root),
        high_water,
    )?;
    let mut candidates = enabled.temperature.and_then(|experiment| {
        let started = candidates::start(config, experiment);
        let report = |error| log("valley", format_args!("no candidates: {error}"));
        started.map_err(report).ok()
    });
    let mut outings = enabled.window.and_then(|settings| {
        let started = outings::start(config, settings);
        let report = |error| log("valley", format_args!("no outings: {error}"));
        started.map_err(report).ok()
    });
    if let Some(lab) = &config.lab {
        demo_models::start(config, &lab.models_dir)?;
    }
    schedule::start(config)?;
    let mut inputs = config
        .lab
        .as_ref()
        .map(|lab| DemoInputs::new(&lab.inputs_dir));
    // Hours that have passed and are not closed yet, the earliest first. While the disk is
    // full, the delivery and everything else go on without them.
    let mut passed = VecDeque::new();
    let mut room = Room::default();
    node.run(|now, clock| {
        if let Some(event) = unsure.take() {
            diary.note(event, now);
        }
        passed.extend(ledger.advance(now));
        if let Some(&cutoff) = passed.front()
            && let Some(digest) = room.attempt(|| {
                // Before the snapshot, so that nothing can come into a closed hour.
                archive.close(cutoff)?;
                catalog.close(cutoff)?;
                stations.close(cutoff)?;
                scenes.close(cutoff)?;
                granules.close(cutoff)?;
                let snapshot = ledger.snapshot(cutoff, config.snapshot_context())?;
                Ok(store.save(&snapshot)?)
            })?
        {
            passed.pop_front();
            if let Some(last) = last_cutoff.replace(cutoff) {
                diary.note_missed(last, cutoff, now);
            }
            let event = Event::Closed {
                cutoff,
                snapshot: digest,
            };
            diary.note(event, now);
            due = Some((cutoff, digest));
            log("valley", format_args!("cutoff {cutoff} closed"));
        }
        if let Some(inputs) = &mut inputs {
            match inputs.receive(clock, &store, &mut ledger) {
                // The next tick reads all of them again.
                Err(error) if is_disk_full(error.as_ref()) => {}
                received => received?,
            }
        }
        if let Some((cutoff, snapshot)) = due.take() {
            if let Some(queue) = &releases
                && queue.send(cutoff).is_err()
            {
                log("valley", "the calculation of the releases has stopped");
                releases = None;
            }
            let models = (&store, &catalog);
            let mut keep = |composition| {
                let what = match composition {
                    Composition::Usual => "forecast of the hut",
                    Composition::WithAifs => "forecast of the hut with AIFS",
                };
                let closed = (cutoff, snapshot);
                match hut::freeze(config, composition, models, closed, || clock.now().ok()) {
                    Ok(Some(hours)) => {
                        log("valley", format_args!("{what} for {cutoff}: {hours} hours"));
                    }
                    Ok(None) => {}
                    // Only the reports suffer.
                    Err(error) => log("valley", format_args!("no {what} for {cutoff}: {error}")),
                }
            };
            keep(Composition::Usual);
            // After the forecast, so that they never delay it.
            if let Some(queue) = &candidates
                && queue.send((cutoff, snapshot)).is_err()
            {
                log("valley", "the calculation of the candidates has stopped");
                candidates = None;
            }
            if let Some(queue) = &outings
                && queue.send((cutoff, snapshot)).is_err()
            {
                log("valley", "the calculation of the outings has stopped");
                outings = None;
            }
            // The experiments need only the usual one and do not wait for the other.
            if config.node.sources.aifs025 {
                keep(Composition::WithAifs);
            }
        }
        Ok(())
    })
}

fn check_geodata(project: &Path, node: &Path, dir: &Path) -> ExitCode {
    let checked = load_valley(project, node).map_err(Into::into);
    match checked.and_then(|config| geodata::report(dir, &config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn prepare_terrain(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    [dir, tiles, new_dir]: [&Path; 3],
) -> ExitCode {
    let config = config.map_err(Into::into);
    match config.and_then(|config| geodata::prepare(dir, tiles, new_dir, &config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn check_config(project: &Path, node: &Path) -> ExitCode {
    match load_valley(project, node) {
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
            println!("valley sha256 {}", config.node_digest);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

//! Trains the calibration for the mark of rain on the kept evenings and tries it on later
//! ones. Only by hand: the server neither trains nor takes a new calibration itself.
//!
//! `register` writes the trial down with its rows before its test begins, `run` trains on
//! these rows and tells whether the log still has the same ones.

use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ala::config::{ConfigError, Loaded, ValleySettings, WindowEval};
use ala::core::{Outing, Window};
use ala::domain::{Interval, Sha256Digest, TimeError, UtcHour, UtcInstant, UtcOffset, UtcSecond};
use ala::ingest::wis2::{MARK_VERSION, WIS2, block_marks, weather_reports};
use ala::ingest::{
    ALGORITHM, CONTROL, FitKey, FitSet, OutingInputs, RainRow, RainTrial, RunChoice, rows_digest,
};
use ala::node::SharedClock;
use ala::store::{ForecastLog, Stations, is_in_time, write_new};
use serde_json::json;

use super::evening::check_zone;
use super::{DAY_H, DIRECTORY, check_state};

const HOUR_S: i64 = 3600;
const DAY_S: i64 = DAY_H * HOUR_S;

/// The reports of the last hour of an outing need so long, those that come later are of no
/// use for the trial.
const TRUTH_DELAY_H: u32 = 24;

/// What to do with a trial.
pub enum Step {
    Register {
        name: String,
        days: u32,
        hours: u32,
        /// First and last evenings of the training and of the test.
        evenings: [UtcHour; 4],
        file: PathBuf,
    },
    Run {
        file: PathBuf,
        dir: PathBuf,
    },
}

impl Step {
    pub fn parse(options: &[OsString]) -> Option<Self> {
        match options {
            [step, name, days, hours, from, to, test_from, test_to, file] if step == "register" => {
                let hour = |text: &OsString| text.to_str()?.parse().ok();
                Some(Self::Register {
                    name: name.to_str()?.to_owned(),
                    days: days.to_str()?.parse().ok()?,
                    hours: hours.to_str()?.parse().ok()?,
                    evenings: [hour(from)?, hour(to)?, hour(test_from)?, hour(test_to)?],
                    file: file.into(),
                })
            }
            [step, file, dir] if step == "run" => Some(Self::Run {
                file: file.into(),
                dir: dir.into(),
            }),
            _ => None,
        }
    }
}

pub fn rain_trial(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    settings: Result<(WindowEval, Sha256Digest), ConfigError>,
    step: Step,
) -> ExitCode {
    let done = config.map_err(Into::into).and_then(|config| {
        let (settings, _) = settings?;
        let now = SharedClock::open(&config)?.trusted();
        make(
            &config,
            &settings,
            step,
            now.ok_or("the time is not known")?,
        )
    });
    match done {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("valley: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(super) fn make(
    config: &Loaded<ValleySettings>,
    settings: &WindowEval,
    step: Step,
    now: UtcInstant,
) -> Result<String, Box<dyn Error>> {
    match step {
        Step::Register {
            name,
            days,
            hours,
            evenings,
            file,
        } => {
            let source = Source::open(config, settings, (days, hours), TRUTH_DELAY_H)?;
            let [from, to, test_from, test_to] = evenings;
            let start = |cutoff| Ok::<_, Box<dyn Error>>(source.window(cutoff)?.interval().start());
            let train = [start(from)?, start(to)?];
            let rows = source.rows(train)?;
            let trial = RainTrial {
                id: name,
                algorithm: ALGORITHM.to_owned(),
                control: CONTROL.to_owned(),
                key: rows
                    .first()
                    .ok_or("the training has no outings")?
                    .key
                    .clone(),
                train,
                test: [start(test_from)?, start(test_to)?],
                truth_delay_h: TRUTH_DELAY_H,
                registered_at: now,
                train_sha256: rows_digest(&rows)?,
                train_rows: rows,
            };
            trial.check()?;
            write(&file, &serde_json::to_vec_pretty(&trial)?)?;
            Ok(format!(
                "registered {} with {} outings",
                trial.id,
                trial.train_rows.len()
            ))
        }
        Step::Run { file, dir } => {
            let text = fs::read(&file).map_err(|error| format!("{}: {error}", file.display()))?;
            let trial: RainTrial = serde_json::from_slice(&text)?;
            let outing = (trial.key.days, trial.key.hours);
            let source = Source::open(config, settings, outing, trial.truth_delay_h)?;
            let test = source.rows(trial.test)?;
            let found = trial.run(&test, now, source.local)?;
            let log = trial.against_log(&source.rows(trial.train)?);
            let fits = FitSet::write(&trial.id, vec![found.entry.clone()])?;
            let report = json!({
                "format": "ala-rain-trial-1",
                "trial_sha256": Sha256Digest::of(&text),
                "fits_sha256": Sha256Digest::of(&fits),
                "program": format!("valley {}", env!("CARGO_PKG_VERSION")),
                "is_in_force": false,
                "training_in_log": log,
                "result": found,
            });
            fs::create_dir(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
            write(&dir.join("trial.json"), &text)?;
            write(&dir.join("test.json"), &serde_json::to_vec(&test)?)?;
            write(&dir.join("fits.json"), &fits)?;
            // The last one: a directory without it is not complete.
            write(
                &dir.join("result.json"),
                &serde_json::to_vec_pretty(&report)?,
            )?;
            Ok(format!(
                "{}: {} outings, {} absent; test {} outings, {} absent, Brier {:.4}, of the \
                 frequency {:.4}. In the log now {} outings of the training are the same, {} are \
                 gone, {} have changed. {}. Nothing is in force",
                trial.id,
                found.days,
                found.absent[0],
                found.test_days,
                found.absent[1],
                found.brier,
                found.control_brier,
                log.same,
                log.gone.len(),
                log.changed.len(),
                if found.has_enough_data {
                    "There is enough data".to_owned()
                } else {
                    format!("Not enough data: {}", found.shortages.join(", "))
                }
            ))
        }
    }
}

/// Never replaces a file: a registered trial stays as it was.
fn write(path: &Path, contents: &[u8]) -> Result<(), Box<dyn Error>> {
    Ok(write_new(path, contents).map_err(|error| format!("{}: {error}", path.display()))?)
}

/// The evening whose outing after so many local dates has this start.
pub(super) fn evening_of(
    start: UtcSecond,
    days: u32,
    anchor_utc_hour: u32,
    local: UtcOffset,
) -> Result<UtcHour, TimeError> {
    let midnight = start.unix() - local.second_of_day(start) - i64::from(days) * DAY_S;
    let anchor = i64::from(anchor_utc_hour) * HOUR_S;
    let evening = midnight + (anchor - midnight).rem_euclid(DAY_S);
    UtcSecond::from_unix(evening)?.try_into()
}

/// Where the rows of one kind of an outing come from.
struct Source<'a> {
    settings: &'a WindowEval,
    local: UtcOffset,
    days: u32,
    hours: u32,
    truth_delay_h: u32,
    log: ForecastLog,
    stations: Stations,
}

impl<'a> Source<'a> {
    fn open(
        config: &Loaded<ValleySettings>,
        settings: &'a WindowEval,
        (days, hours): (u32, u32),
        truth_delay_h: u32,
    ) -> Result<Self, Box<dyn Error>> {
        let local = config.project.utc_offset()?;
        check_zone(&settings.experiment, local)?;
        let root = &config.node.root;
        check_state(root, &["stations", DIRECTORY])?;
        Ok(Self {
            settings,
            local,
            days,
            hours,
            truth_delay_h,
            log: ForecastLog::open(&root.join(DIRECTORY))?,
            stations: Stations::open(root, config.node.mode)?,
        })
    }

    fn window(&self, cutoff: UtcHour) -> Result<Window, Box<dyn Error>> {
        let experiment = &self.settings.experiment;
        let hour = (cutoff.start().unix() / 3600).rem_euclid(DAY_H);
        if hour != i64::from(experiment.anchor_utc_hour) {
            return Err(format!("{cutoff} is not an evening of the experiment").into());
        }
        let start = experiment.start_local_hour;
        let window = Window::after(cutoff, self.local, self.days, start, self.hours);
        Ok(window.ok_or("there is no such outing")?)
    }

    /// Outings of the period that have both the forecast in time and the known outcome.
    fn rows(&self, [first, last]: [UtcSecond; 2]) -> Result<Vec<RainRow>, Box<dyn Error>> {
        let anchor = self.settings.experiment.anchor_utc_hour;
        let mut cutoff = evening_of(first, self.days, anchor, self.local)?;
        let mut rows = Vec::new();
        loop {
            let window = self.window(cutoff)?;
            if window.interval().start() > last {
                return Ok(rows);
            }
            rows.extend(self.row(cutoff, window)?);
            cutoff = cutoff.checked_add(DAY_H)?;
        }
    }

    fn row(&self, cutoff: UtcHour, window: Window) -> Result<Option<RainRow>, Box<dyn Error>> {
        let Some(kept) = OutingInputs::of_evening(&self.log, cutoff)? else {
            return Ok(None);
        };
        let hours = window.interval();
        if !is_in_time(cutoff, kept.frozen_at, hours.start()) {
            return Ok(None);
        }
        let id = &kept.inputs.id;
        let outing = Outing::new(window, id, &kept.inputs.samples());
        let (Some(water), Some((is_marked, mark_ready_at))) =
            (outing.mean_water(), self.mark(hours)?)
        else {
            return Ok(None);
        };
        Ok(Some(RainRow {
            key: FitKey::new(id, RunChoice::Fixed, self.days, window, MARK_VERSION),
            start: hours.start(),
            water,
            is_marked,
            forecast_ready_at: kept.frozen_at,
            mark_ready_at,
        }))
    }

    /// Whether any part of the outing had the mark, as it was known some time after it.
    fn mark(&self, hours: Interval) -> Result<Option<(bool, UtcInstant)>, Box<dyn Error>> {
        let known_at =
            UtcHour::try_from(hours.end())?.checked_add(i64::from(self.truth_delay_h))?;
        let range = (hours.start().into(), hours.end().into());
        let known = self.stations.known_at(known_at, &WIS2.parse()?, range)?;
        let reports = weather_reports(known_at, &known)?;
        let Some(blocks) = block_marks(hours, &reports) else {
            return Ok(None);
        };
        // Only whole outings, as the specification has it. To take those with a gap when
        // they have a mark, and to leave them out when they have none, would make the mark
        // more frequent than it is.
        if !blocks.iter().all(|one| one.is_complete) {
            return Ok(None);
        }
        let is_marked = blocks.iter().any(|one| one.outcome() == Some(true));
        let ready_at = blocks.iter().filter_map(|one| one.ready_at).max();
        Ok(ready_at.map(|ready_at| (is_marked, ready_at)))
    }
}

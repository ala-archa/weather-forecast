//! Learns the errors of the forecasts out of the journal, on demand and apart from the
//! server. A model that was chosen is only in force for the comparisons: nothing that is
//! published depends on it.

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::process::ExitCode;

use ala::config::{ConfigError, Loaded, Station, ValleySettings};
use ala::core::stations::{Trained, Wanted};
use ala::domain::{Sha256Digest, UtcHour};
use ala::ingest::ControlPoint;
use ala::store::Models;

use crate::candidates::neighbour_variants;
use crate::replay::hut_series;

type Config = Result<Loaded<ValleySettings>, ConfigError>;

/// What to do with the models that were learned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action<'a> {
    Show,
    Back,
    Choose(&'a OsStr),
    /// Compares a model with its control on everything known by a time.
    Judge(&'a OsStr, &'a OsStr),
}

impl<'a> Action<'a> {
    pub fn parse(options: &'a [OsString]) -> Option<Self> {
        match options {
            [one] if one == "show" => Some(Self::Show),
            [one] if one == "back" => Some(Self::Back),
            [one, digest] if one == "choose" => Some(Self::Choose(digest)),
            [one, digest, at] if one == "judge" => Some(Self::Judge(digest, at)),
            _ => None,
        }
    }
}

pub fn train(config: Config, variant: &OsStr, times: [&OsString; 2]) -> ExitCode {
    let done = config.map_err(Into::into).and_then(|config| {
        let [from, until] = times.map(|text| text.to_string_lossy().parse::<UtcHour>());
        learn(&config, &variant.to_string_lossy(), (from?, until?))
    });
    tell(done)
}

pub fn change(config: Config, action: Action<'_>) -> ExitCode {
    tell(
        config
            .map_err(Into::into)
            .and_then(|config| act(&config, action)),
    )
}

fn tell(done: Result<String, Box<dyn Error>>) -> ExitCode {
    match done {
        Ok(text) => {
            println!("{}", text.trim_end());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("valley: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The hut as it stands in the settings now, with the only compositions that are learned:
/// the uncorrected ones with the common way to the height.
fn wanted<'a>(station: &'a Station, variant: &'a str) -> Result<Wanted<'a>, Box<dyn Error>> {
    if !neighbour_variants().iter().any(|one| one == variant) {
        return Err(format!("{variant} is not a composition that can be learned").into());
    }
    Ok(Wanted {
        variant,
        station: &station.id,
        station_version: ControlPoint::hut(station.location(), station.elevation_m).version(),
    })
}

fn learn(
    config: &Loaded<ValleySettings>,
    variant: &str,
    (from, until): (UtcHour, UtcHour),
) -> Result<String, Box<dyn Error>> {
    let wanted = wanted(&config.project.station, variant)?;
    if from >= until {
        return Err("the times must follow each other".into());
    }
    let root = &config.node.root;
    // The stores create themselves, a mistake in the path must not leave empty ones.
    if !root.is_dir() {
        return Err(format!("{}: there is no state", root.display()).into());
    }
    let site = hut_series(config, variant, (from, until))?;
    let program = format!("valley {}", env!("CARGO_PKG_VERSION"));
    let (model, failures) = Trained::learn(&site, wanted, (from, until), program)?;
    let mut text = String::new();
    for (lead, reason) in &failures {
        writeln!(text, "+{lead} h: no model, {reason}")?;
    }
    if model.lines.is_empty() {
        return Err(format!("nothing was learned\n{}", text.trim_end()).into());
    }
    text += &describe(&model)?;
    let digest = Models::at(root).keep(&model)?;
    writeln!(text, "kept as {digest}, not chosen")?;
    Ok(text)
}

fn act(config: &Loaded<ValleySettings>, action: Action<'_>) -> Result<String, Box<dyn Error>> {
    let models = Models::at(&config.node.root);
    let station = &config.project.station;
    match action {
        Action::Show => {
            let Some(digest) = models.last_chosen()? else {
                return Ok("no model is chosen".to_owned());
            };
            let model = models.read(digest)?;
            model.check(wanted(station, &model.variant)?)?;
            Ok(format!("chosen {digest}\n{}", describe(&model)?))
        }
        Action::Back => Ok(match models.go_back()? {
            Some(digest) => format!("chosen {digest}"),
            None => "no model is chosen any more".to_owned(),
        }),
        Action::Choose(digest) => {
            let digest: Sha256Digest = digest.to_string_lossy().parse()?;
            let model = models.read(digest)?;
            models.choose(digest, wanted(station, &model.variant)?)?;
            Ok(format!("chosen {digest}"))
        }
        Action::Judge(digest, at) => {
            let model = models.read(digest.to_string_lossy().parse()?)?;
            model.check(wanted(station, &model.variant)?)?;
            judged(config, &model, at.to_string_lossy().parse()?)
        }
    }
}

/// Later data than those of the training, and the control that was chosen then. Whatever
/// comes out, nothing is put in force.
fn judged(
    config: &Loaded<ValleySettings>,
    model: &Trained,
    at: UtcHour,
) -> Result<String, Box<dyn Error>> {
    if at <= model.until {
        return Err("only the time after the training tells anything".into());
    }
    // The errors of the month before the first forecast belong to its control.
    let site = hut_series(config, &model.variant, (model.from, at))?;
    let local = config.project.utc_offset()?;
    let mut text = describe(model)?;
    for &lead in model.lines.keys() {
        let Some(found) = model.judge(&site, lead, at, local) else {
            writeln!(text, "+{lead} h: no control")?;
            continue;
        };
        write!(
            text,
            "+{lead} h: {}, {} hours of {} dates",
            found.decision, found.hours, found.dates
        )?;
        if let Some((own, control)) = found.mae {
            write!(text, ", mean error {own:.3} against {control:.3} C")?;
        }
        if let Some((low, high)) = found.interval {
            write!(text, ", difference from {low:.3} to {high:.3}")?;
        }
        let (own, control) = found.missed;
        writeln!(text, ", missed cold hours {own} against {control}")?;
    }
    Ok(text)
}

fn describe(model: &Trained) -> Result<String, std::fmt::Error> {
    let mut text = String::new();
    let (from, until) = (model.from, model.until);
    writeln!(
        text,
        "{} at {}, {from} to {until}",
        model.variant, model.station
    )?;
    writeln!(
        text,
        "learned by {}, rows {}",
        model.program, model.rows_sha256
    )?;
    for (lead, line) in &model.lines {
        let (rows, strength, limit) = (line.rows, line.strength, line.limit);
        writeln!(
            text,
            "+{lead} h: {rows} rows, strength {strength}, at most {limit:.1} C"
        )?;
        if let Some(control) = model.controls.get(lead) {
            write!(text, "    control {}, out of", control.method.name())?;
            for one in &control.tried {
                let refused = if one.is_allowed { "" } else { " (misses cold)" };
                write!(text, " {} {:.3}{refused}", one.method.name(), one.mae)?;
            }
            writeln!(text)?;
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::tests::{MIX, hour, with_forecasts};

    /// Neither the same as the measurements nor the same all the time.
    fn told(number: i64) -> f64 {
        3.0 * (number as f64 * 0.7).sin()
    }

    #[test]
    fn journal_gives_a_model_that_is_chosen_and_taken_back() {
        let valley = with_forecasts("train", told);
        let config = &valley.config;
        let times = (hour(-600), hour(0));
        let learned = learn(config, MIX, times).unwrap();
        for lead in [1, 3, 6] {
            assert!(learned.contains(&format!("+{lead} h: 2")), "{learned}");
        }
        // The later hours have too few rows, and that is told.
        for lead in [12, 24] {
            assert!(
                learned.contains(&format!("+{lead} h: no model")),
                "{learned}"
            );
        }
        let digest = learned.split("kept as ").nth(1).unwrap();
        let digest = OsString::from(digest.split(',').next().unwrap());
        // The same journal gives the same model.
        assert_eq!(learn(config, MIX, times).unwrap(), learned);

        let act = |action| act(config, action);
        assert_eq!(act(Action::Show).unwrap(), "no model is chosen");
        act(Action::Choose(&digest)).unwrap();
        let shown = act(Action::Show).unwrap();
        assert!(shown.contains(digest.to_str().unwrap()) && shown.contains(MIX));
        // The hut was moved in the settings.
        let mut moved = config.clone();
        moved.project.station.elevation_m += 1.0;
        let refused = super::act(&moved, Action::Show).unwrap_err().to_string();
        assert!(refused.contains("place of the station"), "{refused}");
        let refused = super::act(&moved, Action::Choose(&digest)).unwrap_err();
        assert!(refused.to_string().contains("place of the station"));

        let earlier = learn(config, MIX, (hour(-600), hour(-1))).unwrap();
        let earlier = OsString::from(&earlier.split("kept as ").nth(1).unwrap()[..64]);
        let judged = |at: i64| {
            let at = OsString::from(hour(at).to_string());
            super::act(config, Action::Judge(&earlier, &at))
        };
        let refused = judged(-1).unwrap_err().to_string();
        assert!(refused.contains("after the training"), "{refused}");
        // There is nothing after the gap yet, and that decides nothing.
        let judged = judged(0).unwrap();
        assert!(judged.contains("control "), "{judged}");
        assert!(judged.contains("+1 h: insufficient, 0 hours"), "{judged}");

        assert_eq!(act(Action::Back).unwrap(), "no model is chosen any more");
        assert!(act(Action::Back).is_err());
        assert!(act(Action::Choose(OsStr::new("abc"))).is_err());
    }

    #[test]
    fn short_or_wrong_training_leaves_nothing() {
        let valley = with_forecasts("train-short", told);
        let of = |variant: &str, times| {
            let refused = learn(&valley.config, variant, times).unwrap_err();
            refused.to_string()
        };
        let few = of(MIX, (hour(-239), hour(0)));
        assert!(few.contains("nothing was learned"), "{few}");
        assert!(few.contains("+1 h: no model"), "{few}");
        assert!(of(MIX, (hour(0), hour(0))).contains("follow"));
        assert!(of("trio/nearest/moist", (hour(-600), hour(0))).contains("not a composition"));
        assert!(!valley.config.node.root.join("models").exists());
    }

    #[test]
    fn wrong_actions_are_not_understood() {
        let parse = |words: &[&str]| {
            let words: Vec<OsString> = words.iter().map(OsString::from).collect();
            Action::parse(&words).is_some()
        };
        assert!(parse(&["show"]) && parse(&["back"]) && parse(&["choose", "x"]));
        assert!(parse(&["judge", "x", "y"]) && !parse(&["judge", "x"]));
        assert!(!parse(&[]) && !parse(&["choose"]) && !parse(&["show", "x"]));
    }
}

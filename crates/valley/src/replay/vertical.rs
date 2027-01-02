//! Compares the ways to carry the temperature of one source to the height of the hut, all
//! against the common one and before any correction by measurements.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;

use serde_json::Value;

use ala::core::{Case, Period, SampleKind, Shift, score};
use ala::domain::{UtcHour, UtcOffset};

use super::output::{Leads, cell, errors, groups};
use super::{Findings, Pair};

/// How the ground of the source lies to that of the place. All nodes that take part have
/// to agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Direction {
    Any,
    Up,
    Down,
    Level,
    Mixed,
    Unknown,
}

impl Direction {
    fn name(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Up => "up",
            Self::Down => "down",
            Self::Level => "level",
            Self::Mixed => "mixed",
            Self::Unknown => "unknown",
        }
    }
}

/// Of the free air, by the levels of the source itself. The compared temperatures do not
/// decide it, so it is the same for all ways.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Regime {
    Any,
    Inversion,
    Normal,
    /// The nodes do not agree.
    Mixed,
    Unknown,
}

impl Regime {
    fn name(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Inversion => "inversion",
            Self::Normal => "normal",
            Self::Mixed => "mixed",
            Self::Unknown => "unknown",
        }
    }
}

/// What the ways have in common at one hour of one forecast.
#[derive(Debug, Clone, Copy)]
struct Setting {
    direction: Direction,
    regime: Regime,
    /// Smallest and largest among the nodes, in metres from their ground to that of the
    /// place.
    rises: Option<(f64, f64)>,
}

impl Setting {
    const UNKNOWN: Self = Self {
        direction: Direction::Unknown,
        regime: Regime::Unknown,
        rises: None,
    };
}

/// Cases of one group and the span of the heights in it.
#[derive(Default)]
struct Group {
    cases: Vec<Case>,
    rises: Option<(f64, f64)>,
}

fn wider(one: Option<(f64, f64)>, other: Option<(f64, f64)>) -> Option<(f64, f64)> {
    match (one, other) {
        (Some((low, high)), Some((low_2, high_2))) => Some((low.min(low_2), high.max(high_2))),
        _ => one.or(other),
    }
}

/// Table of the comparison: for every source, grid and way one row of the hours that both
/// ways have, and one of the hours that only the common way has. The latter has the error
/// of the common way there, so that losing the hard hours does not look like a gain.
pub fn table(run_id: &str, availability: &str, found: &Findings) -> Result<String, Box<dyn Error>> {
    let mut text = "run_id,availability_mode,sample,source,source_geometry,way,control,direction,\
                    regime,period,lead_axis,lead_from,lead_to,rise_min_m,rise_max_m,n_planned,\
                    n_truth,n_forecast,n_control,n_pairs,n_targets,n_days,mae,bias,p90_abs,rmse,\
                    mae_control,delta_mae\n"
        .to_owned();
    let mut by_method = BTreeMap::<&str, Vec<&Pair>>::new();
    for pair in &found.pairs {
        by_method.entry(&pair.method).or_default().push(pair);
    }
    let of_way = |place: &str, way: Shift| by_method.get(format!("{place}/{}", way.id()).as_str());
    let settings = settings(found)?;
    // The mixes have the common way only.
    let is_compared = |place: &&str| of_way(place, Shift::Raw).is_some();
    let common = format!("/{}", Shift::K65.id());
    let places = by_method.keys().filter_map(|one| one.strip_suffix(&common));
    for place in places.filter(is_compared) {
        let source = place.replace('/', ",");
        let controls = of_way(place, Shift::K65).into_iter().flatten();
        let controls: BTreeMap<_, _> = controls
            .map(|pair| ((pair.cutoff, pair.frame), pair.forecast.ok()))
            .collect();
        for way in Shift::ALL.into_iter().filter(|way| *way != Shift::K65) {
            let Some(pairs) = of_way(place, way) else {
                continue;
            };
            for (key, group) in grouped(place, pairs, &controls, (&settings, found.local)) {
                let ((direction, regime, period), (axis, first, last)) = key;
                let common = Shift::K65.id();
                let (low, high) = group.rises.unzip();
                for (sample, one) in [
                    (
                        "paired",
                        score(SampleKind::Paired, &group.cases, found.local),
                    ),
                    (
                        "lost",
                        score(SampleKind::Service, lost(&group.cases), found.local),
                    ),
                ] {
                    // Without a value of its own the way has no errors either.
                    let own = one.errors.filter(|_| sample == "paired");
                    let control = one.control_errors;
                    let errors = match own {
                        Some(_) => errors(own, control),
                        None => format!(
                            ",,,,{},",
                            cell(control.map(|one| format!("{:.6}", one.mae)))
                        ),
                    };
                    let _ = writeln!(
                        text,
                        "{run_id},{availability},{sample},{source},{},{common},{},{},{},{axis},\
                         {first},{last},{},{},{},{},{},{},{},{},{},{errors}",
                        way.id(),
                        direction.name(),
                        regime.name(),
                        period.name(),
                        cell(low),
                        cell(high),
                        one.planned,
                        one.truths,
                        one.forecasts,
                        one.controls,
                        one.pairs,
                        one.targets,
                        one.days,
                    );
                }
            }
        }
    }
    Ok(text)
}

fn lost(cases: &[Case]) -> impl Iterator<Item = &Case> {
    cases
        .iter()
        .filter(|case| case.forecast.is_none() && case.control.is_some())
}

type Key = ((Direction, Regime, Period), Leads);

fn grouped(
    place: &str,
    pairs: &[&Pair],
    controls: &BTreeMap<(UtcHour, u32), Option<f64>>,
    (settings, local): (&Settings<'_>, UtcOffset),
) -> BTreeMap<Key, Group> {
    let mut found = BTreeMap::<Key, Group>::new();
    for pair in pairs {
        let setting = settings.get(&(place, pair.cutoff, pair.target));
        let setting = setting.copied().unwrap_or(Setting::UNKNOWN);
        let case = Case {
            target: pair.target,
            forecast: pair.forecast.ok(),
            control: controls.get(&(pair.cutoff, pair.frame)).copied().flatten(),
            truth: pair.truth.as_ref().ok().copied(),
        };
        // The season is in the common table, here the groups would be too small.
        let [all, part, _] = Period::of(pair.target, local);
        for leads in groups(pair) {
            for direction in [Direction::Any, setting.direction] {
                for regime in [Regime::Any, setting.regime] {
                    for period in [all, part] {
                        let key = ((direction, regime, period), leads);
                        let group = found.entry(key).or_default();
                        group.cases.push(case);
                        group.rises = wider(group.rises, setting.rises);
                    }
                }
            }
        }
    }
    found
}

/// By the source with its grid, the cutoff and the hour.
type Settings<'a> = BTreeMap<(&'a str, UtcHour, UtcHour), Setting>;

fn settings(found: &Findings) -> Result<Settings<'_>, Box<dyn Error>> {
    let by_key: BTreeMap<_, _> = found
        .forecasts
        .iter()
        .map(|one| ((one.variant.as_str(), one.cutoff), one))
        .collect();
    let mut settings = BTreeMap::new();
    for forecast in &found.forecasts {
        // The temperature as it is has the least needs, so its nodes are known for sure.
        let Some(place) = forecast.variant.strip_suffix("/raw") else {
            continue;
        };
        let height = forecast.details["height_m"].as_f64();
        let height = height.ok_or("a candidate without the height of the place")?;
        let free = format!("{place}/{}", Shift::Free.id());
        let free = by_key.get(&(free.as_str(), forecast.cutoff));
        for (number, hour) in forecast.hours.iter().enumerate() {
            let Ok(target) = UtcHour::try_from(hour.start) else {
                continue;
            };
            let own: Value = serde_json::from_str(&hour.details)?;
            let rises = rises(&forecast.details, &own, height);
            let regime = match free.and_then(|one| one.hours.get(number)) {
                Some(hour) => regime(&serde_json::from_str(&hour.details)?),
                None => Regime::Unknown,
            };
            let setting = Setting {
                direction: rises.map_or(Direction::Unknown, direction),
                regime,
                rises,
            };
            settings.insert((place, forecast.cutoff, target), setting);
        }
    }
    Ok(settings)
}

/// Absent unless the height of every node that has taken part is known.
fn rises(details: &Value, hour: &Value, height: f64) -> Option<(f64, f64)> {
    let run = usize::try_from(hour["run"].as_u64()?).ok()?;
    let nodes = details["sources"][0]["runs"][run]["nodes"].as_array()?;
    let mut found = None;
    for index in hour["nodes"].as_array()? {
        let node = nodes.iter().find(|node| node["index"] == *index)?;
        let rise = height - node["surface_m"].as_f64()?;
        found = wider(found, Some((rise, rise)));
    }
    found
}

fn direction((low, high): (f64, f64)) -> Direction {
    if low > 0.0 {
        Direction::Up
    } else if high < 0.0 {
        Direction::Down
    } else if low == 0.0 && high == 0.0 {
        Direction::Level
    } else {
        Direction::Mixed
    }
}

fn regime(hour: &Value) -> Regime {
    let gradients = hour["gradients"].as_array();
    let gradients: Option<Vec<f64>> = gradients.into_iter().flatten().map(Value::as_f64).collect();
    match gradients.as_deref() {
        None | Some([]) => Regime::Unknown,
        Some(all) if all.iter().all(|one| *one > 0.0) => Regime::Inversion,
        Some(all) if all.iter().all(|one| *one <= 0.0) => Regime::Normal,
        Some(_) => Regime::Mixed,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn nodes_have_to_agree() {
        assert_eq!(direction((1.0, 370.0)), Direction::Up);
        assert_eq!(direction((-317.0, -0.5)), Direction::Down);
        assert_eq!(direction((0.0, 0.0)), Direction::Level);
        assert_eq!(direction((-1.0, 1.0)), Direction::Mixed);
        assert_eq!(direction((0.0, 1.0)), Direction::Mixed);
        let of = |gradients: Value| regime(&json!({ "gradients": gradients }));
        assert_eq!(of(json!([0.1, 5.0])), Regime::Inversion);
        assert_eq!(of(json!([-10.0, 0.0])), Regime::Normal);
        assert_eq!(of(json!([-1.0, 1.0])), Regime::Mixed);
        // What is not known is no kind of weather.
        for gradients in [json!([]), json!([null, 1.0]), Value::Null] {
            assert_eq!(of(gradients), Regime::Unknown);
        }
        assert_eq!(regime(&json!({})), Regime::Unknown);
    }

    #[test]
    fn height_of_every_node_is_needed() {
        let node = |index: u32, surface_m: Value| json!({"index": index, "surface_m": surface_m});
        let nodes = json!([
            node(4, json!(3000.0)),
            node(7, json!(3500.0)),
            node(9, Value::Null)
        ]);
        let details = json!({"sources": [{"runs": [{"nodes": []}, {"nodes": nodes}]}]});
        let of = |nodes: Value| rises(&details, &json!({"run": 1, "nodes": nodes}), 3370.0);
        assert_eq!(of(json!([4, 7])), Some((-130.0, 370.0)));
        // Only those that have taken part.
        assert_eq!(of(json!([4])), Some((370.0, 370.0)));
        for nodes in [json!([4, 9]), json!([4, 5]), json!([])] {
            assert_eq!(of(nodes), None);
        }
        assert_eq!(rises(&details, &json!({}), 3370.0), None);
    }
}

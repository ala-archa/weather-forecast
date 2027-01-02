//! What the errors at the stations around the hut have to do with those of the hut, and
//! whether they would have helped it. The rules were fixed in `reports/57-protocol.md`.
//!
//! Everything is made anew of the uncorrected forecasts of the journal and of what was
//! known about the measurements at each cutoff. The kept corrections have no part in it.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::error::Error;
use std::fmt::Write as _;

use ala::config::{Loaded, ValleySettings};
use ala::core::stations::{
    Carried, Decision, Duel, Factors, Hourly, Judged, Kind, LEADS, Measured, OUTAGES_H, Outages,
    Own, PARTS, Place, Question, Site, Split, Told, Version, Ways, Withheld, carried, conclude,
    daily_change, judge, learn, own, regional, relation, ways, without_cycle,
};
use ala::domain::{Reading, Sha256Digest, SourceId, TimeError, UtcHour, UtcInstant, UtcOffset};
use ala::ingest::isoc::{self, ISOC, STREAMS, between_window, station_label};
use ala::ingest::{ControlPoint, control_points, hourly_label, label_window};
use ala::store::{Archive, ForecastKey, ForecastLog, Stations, is_in_time};

use super::Span;
use super::output::cell;
use crate::candidates::history::{Inputs, Nodes};
use crate::candidates::{neighbour_variants, neighbours};

/// Hours before the first cutoff whose forecasts may still teach the month.
const PAST_H: i64 = 815 + 24;
/// Per cent of the cutoffs that teach, the rest is judged after a gap.
const TAUGHT_PER_CENT: usize = 60;

type Change = fn(&Hourly, UtcOffset) -> Hourly;

/// Changes of the errors before they are compared.
const KINDS: [(&str, Change); 3] = [
    ("plain", |values, _| values.clone()),
    ("daily_change", |values, _| daily_change(values)),
    ("without_cycle", without_cycle),
];

/// All stations with a column stand in the basin of one river. The specification does not
/// tell, it is the map that does.
const VALLEY: &str = "Ala-Archa";

/// The lead, the times with the local clock and all cutoffs.
type Trial<'a> = (u32, (Span, Split, UtcOffset), &'a [UtcHour]);

/// Files of a report by their names.
pub type Tables = Vec<(&'static str, String)>;

/// Place with its measurements.
struct Station {
    point: ControlPoint,
    /// Without any forecast yet.
    truths: Site,
    /// The other way to match the measurements, only for a comparison.
    between: Hourly,
}

/// One composition at one station.
struct Column {
    site: Site,
    nodes: BTreeMap<Sha256Digest, Vec<Nodes>>,
}

pub fn tables(
    (run_id, availability): (&str, &str),
    config: &Loaded<ValleySettings>,
    span: Span,
) -> Result<Tables, Box<dyn Error>> {
    let stations = stations(config, span, false)?;
    let log = ForecastLog::open(&config.node.root)?;
    let cutoffs = span.cutoffs()?;
    let taught = i64::try_from(cutoffs.len() * TAUGHT_PER_CENT / 100)?;
    let split = Split::at(span.from.checked_add(taught)?).ok_or(TimeError::OutOfRange)?;
    let local = config.project.utc_offset()?;
    let head = format!("{run_id},{availability}");
    let mut relations = "run_id,availability_mode,composition,lead,station_a,station_b,\
                         version_a,version_b,instrument_a,instrument_b,series_a,series_b,\
                         label_b,values,sources,shared_nodes,n,n_dates,n_blocks,r,r_lo,r_hi,\
                         r_temperature,mae_a,mae_b\n"
        .to_owned();
    let mut trials = "run_id,availability_mode,composition,lead,station,instrument,work,sample,\
                      method,control,taught_until,judged_from,n_taught,factor_local,\
                      factor_remote,factor_both_hut,factor_both_station,n_planned,n_paired,\
                      n_dates,n_blocks,n_spells,mae,bias,mae_control,bias_control,delta_mae,\
                      ci_lo,ci_hi,missed,missed_control,decision\n"
        .to_owned();
    let mut transfers = "run_id,availability_mode,composition,lead,withheld,method,station,\
                         judged_from,n_taught,factor,n_planned,n_paired,n_dates,n_blocks,\
                         n_spells,mae,bias,mae_control,bias_control,delta_mae,ci_lo,ci_hi,\
                         missed,missed_control,decision\n"
        .to_owned();
    for name in neighbour_variants() {
        let columns: Vec<Column> = stations
            .iter()
            .map(|station| station.column(&log, span, &name))
            .collect::<Result<_, _>>()?;
        for lead in LEADS {
            let head = format!("{head},{name},{lead}");
            related(
                &mut relations,
                &head,
                (&stations, &columns),
                lead,
                (span, local),
            );
            let trial = (lead, (span, split, local), cutoffs.as_slice());
            tried(&mut trials, &head, (&stations, &columns), trial);
            transferred(&mut transfers, &head, (&stations, &columns), trial);
        }
    }
    let coverage = coverage(&head, &stations, (span, split), &cutoffs);
    Ok(vec![
        ("stations.csv", relations),
        ("neighbours.csv", trials),
        ("station_outages.csv", coverage),
        ("transfer.csv", transfers),
    ])
}

/// Forecasts of one composition for the hut and what was measured there, everything as it
/// was known at `until`.
pub fn hut(
    config: &Loaded<ValleySettings>,
    variant: &str,
    (from, until): (UtcHour, UtcHour),
) -> Result<Site, Box<dyn Error>> {
    let span = Span {
        from,
        to: until,
        as_of: until,
    };
    let stations = stations(config, span, true)?;
    let hut = stations.first().ok_or("there is no hut")?;
    Ok(hut
        .column(&ForecastLog::open(&config.node.root)?, span, variant)?
        .site)
}

/// The hut first.
fn stations(
    config: &Loaded<ValleySettings>,
    span: Span,
    is_only_hut: bool,
) -> Result<Vec<Station>, Box<dyn Error>> {
    let root = &config.node.root;
    let hut = &config.project.station;
    let points = control_points(ControlPoint::hut(hut.location(), hut.elevation_m));
    let archive = Archive::open(root, config.node.state_stream.clone())?;
    let known = Stations::open(root, config.node.mode)?;
    let source: SourceId = ISOC.parse()?;
    let near = neighbours(config.project.area.grid())?;
    let first = span.from.checked_add(-PAST_H)?;
    let hours = u32::try_from(span.as_of.hours_since(first))?;
    let mut found = Vec::new();
    for point in points {
        let site = near
            .iter()
            .find(|site| point.id == format!("{ISOC}/{}", site.name));
        if !found.is_empty() && (is_only_hut || site.is_none()) {
            continue;
        }
        let (mut truths, mut between) = (Site::default(), Hourly::new());
        for hour in first.range(hours)? {
            let window = label_window(hour)?;
            let last = |ready: Option<UtcInstant>| ready.map(ceil).transpose();
            let versions = match site {
                None => versions(hour, span.as_of, |at| {
                    let known = archive.known_at(at, window)?;
                    let label = hourly_label(hour, at, &known)?;
                    let measured =
                        label.and_then(|label| measured(label.observed_at, &label.temperature, 1));
                    Ok((measured, last(known.iter().map(|one| one.ready_at).max())?))
                })?,
                Some(site) => versions(hour, span.as_of, |at| {
                    let known = known.known_at(at, &source, window)?;
                    let label = station_label(hour, at, site.name, &known, STREAMS)?.ok();
                    let measured = label.and_then(|label| {
                        let instrument = label.stream.sensor_epoch;
                        measured(label.observed_at, &label.temperature, instrument)
                    });
                    let ready = known.values().flatten().map(|one| one.ready_at).max();
                    Ok((measured, last(ready)?))
                })?,
            };
            for version in versions {
                truths.learn(hour, version);
            }
            if let Some(site) = site {
                let known = known.known_at(span.as_of, &source, between_window(hour)?)?;
                let line = isoc::between(hour, span.as_of, site.name, &known, STREAMS)?;
                between.extend(line.map(|line| (hour, line.value)));
            }
        }
        found.push(Station {
            point,
            truths,
            between,
        });
    }
    Ok(found)
}

fn measured(
    observed_at: UtcInstant,
    temperature: &Reading<f64>,
    instrument: u32,
) -> Option<Measured> {
    let Reading::Valid(value) = temperature else {
        return None;
    };
    Some(Measured {
        observed_at,
        value: *value,
        instrument,
    })
}

/// The first cutoff at which something ready at the given time is known.
fn ceil(ready_at: UtcInstant) -> Result<UtcHour, TimeError> {
    let hour = UtcHour::floor(ready_at.second());
    if ready_at > hour.start().into() {
        return hour.checked_add(1);
    }
    Ok(hour)
}

/// Everything that was ever known about an hour. `at` tells what was known at a cutoff
/// and since when nothing had changed.
fn versions(
    hour: UtcHour,
    as_of: UtcHour,
    at: impl Fn(UtcHour) -> Result<(Option<Measured>, Option<UtcHour>), Box<dyn Error>>,
) -> Result<Vec<Version>, Box<dyn Error>> {
    // Its window is closed by the next hour.
    let first = hour.checked_add(1)?;
    let mut found = Vec::new();
    let mut cutoff = as_of;
    while cutoff >= first {
        let (measured, changed) = at(cutoff)?;
        let since = changed.map_or(first, |changed| changed.max(first));
        found.push(Version { since, measured });
        cutoff = since.checked_add(-1)?;
    }
    Ok(found)
}

impl Station {
    /// Forecasts of one composition that were made in time and are known by now.
    fn column(
        &self,
        log: &ForecastLog,
        span: Span,
        variant: &str,
    ) -> Result<Column, Box<dyn Error>> {
        let mut site = self.truths.clone();
        let mut nodes = BTreeMap::new();
        let first = span.from.checked_add(-PAST_H)?;
        let count = u32::try_from(span.to.hours_since(first))? + 1;
        for cutoff in first.range(count)? {
            let key = ForecastKey {
                cutoff,
                site: self.point.id.clone(),
                site_version: self.point.version(),
                variant: variant.to_owned(),
            };
            let Some(kept) = log.read(&key)? else {
                continue;
            };
            if kept.frozen_at > span.as_of.start().into() {
                continue;
            }
            let inputs = Inputs::new(&kept)?;
            for lead in LEADS {
                let valid = cutoff.checked_add(i64::from(lead))?;
                let hour = kept.hours.iter().find(|one| one.start == valid.start());
                let Some((hour, value)) =
                    hour.and_then(|hour| Some((hour, *hour.temperature.as_ref().ok()?)))
                else {
                    continue;
                };
                if !is_in_time(cutoff, kept.frozen_at, hour.start) {
                    continue;
                }
                let series = inputs.series(hour)?.digest()?;
                if let Entry::Vacant(entry) = nodes.entry(series) {
                    entry.insert(inputs.nodes(hour)?);
                }
                let told = Told {
                    frozen_at: kept.frozen_at,
                    value,
                    series,
                };
                site.tell(lead, valid, told);
            }
        }
        Ok(Column { site, nodes })
    }
}

/// Compares every pair of stations, each instrument and each series of forecasts apart.
fn related(
    text: &mut String,
    head: &str,
    (stations, columns): (&[Station], &[Column]),
    lead: u32,
    (span, local): (Span, UtcOffset),
) {
    let errors: Vec<_> = columns
        .iter()
        .map(|column| column.site.errors(lead, span.as_of))
        .collect();
    for (number, (one, own)) in stations.iter().zip(&errors).enumerate() {
        let others = stations.iter().zip(&errors).enumerate().skip(number + 1);
        for (other_number, (other, others)) in others {
            for (kind, (errors, temperatures)) in own {
                for (other_kind, (other_errors, other_temperatures)) in others {
                    let nodes = |number: usize, (_, series): &Kind| {
                        let nodes = columns.get(number)?.nodes.get(series)?;
                        Some(nodes.as_slice())
                    };
                    let shared = shared(
                        nodes(number, kind).unwrap_or_default(),
                        nodes(other_number, other_kind).unwrap_or_default(),
                    );
                    let mut row = |label: &str, errors: &Hourly, others: &Hourly| {
                        let warmth = relation(temperatures, other_temperatures).r;
                        for (values, change) in KINDS {
                            let found = relation(&change(errors, local), &change(others, local));
                            if found.hours == 0 {
                                continue;
                            }
                            let is_plain = values == "plain";
                            let common = |of: &Hourly, with: &Hourly| {
                                let of = of.iter().filter(|(hour, _)| with.contains_key(hour));
                                let sizes: Vec<f64> = of.map(|(_, one)| one.abs()).collect();
                                let mean = sizes.iter().sum::<f64>() / sizes.len() as f64;
                                is_plain.then_some(mean)
                            };
                            let _ = writeln!(
                                text,
                                "{head},{},{},{},{},{},{},{},{},{label},{values},{},{},{},{},{},\
                                 {},{},{},{},{},{}",
                                one.point.id,
                                other.point.id,
                                short(one.point.version()),
                                short(other.point.version()),
                                kind.0,
                                other_kind.0,
                                short(kind.1),
                                short(other_kind.1),
                                shared.0,
                                shared.1,
                                found.hours,
                                found.dates,
                                found.blocks,
                                number_cell(found.r),
                                number_cell(found.interval.map(|(low, _)| low)),
                                number_cell(found.interval.map(|(_, high)| high)),
                                number_cell(warmth.filter(|_| is_plain)),
                                number_cell(common(errors, others)),
                                number_cell(common(others, errors)),
                            );
                        }
                    };
                    row("nearest", errors, other_errors);
                    if number > 0 || other.point.id != big() {
                        continue;
                    }
                    // Both ways to match the measurements in the same hours.
                    let line = |(hour, error): (&UtcHour, &f64)| {
                        let nearest = other_temperatures.get(hour)?;
                        let between = other.between.get(hour)?;
                        Some((*hour, (*error, error + nearest - between)))
                    };
                    let both: BTreeMap<_, _> = other_errors.iter().filter_map(line).collect();
                    let of = |pick: fn(&(f64, f64)) -> f64| -> Hourly {
                        both.iter().map(|(hour, one)| (*hour, pick(one))).collect()
                    };
                    row("nearest_common", errors, &of(|one| one.0));
                    row("between_common", errors, &of(|one| one.1));
                }
            }
        }
    }
}

/// The station that measures twice an hour.
fn big() -> String {
    format!("{ISOC}/{}", isoc::BIG_ALA_ARCHA.name)
}

/// Sources of the composition and how many of them have a node that both stations use.
/// The errors of such stations are partly one and the same error.
fn shared(one: &[Nodes], other: &[Nodes]) -> (usize, usize) {
    let common = one.iter().zip(other);
    let common = common.filter(|(one, other)| !one.is_disjoint(other));
    (one.len(), common.count())
}

fn short(digest: Sha256Digest) -> String {
    digest.to_string().chars().take(12).collect()
}

fn number_cell(value: Option<f64>) -> String {
    cell(value.map(|value| format!("{value:.6}")))
}

fn works() -> impl Iterator<Item = Option<u32>> {
    [None].into_iter().chain(OUTAGES_H.map(Some))
}

fn work_name(work: Option<u32>) -> String {
    work.map_or("usual".to_owned(), |hours| format!("hidden_{hours}h"))
}

/// The usual work and the outages that were planned before, each made from the beginning.
fn tried(
    text: &mut String,
    head: &str,
    (stations, columns): (&[Station], &[Column]),
    (lead, (span, split, local), cutoffs): Trial<'_>,
) {
    let mut all = stations.iter().zip(columns);
    let Some((_, hut)) = all.next() else { return };
    let hut = &hut.site;
    let measured = hut.measured(span.as_of);
    let none = Outages::default();
    let usual = own(hut, lead, cutoffs, &none);
    let rows: Vec<(Option<u32>, Outages, Vec<Own>)> = works()
        .map(|work| {
            let outages = work.map_or(none.clone(), |hours| {
                Outages::planned(hours, split.from, span.to)
            });
            let rows = work.map_or(usual.clone(), |_| own(hut, lead, cutoffs, &outages));
            (work, outages, rows)
        })
        .collect();
    for (station, near) in all {
        let factors = learn(hut, &near.site, &usual, split);
        for (work, outages, rows) in &rows {
            let mut ways = ways((hut, &near.site), rows, &factors, split, span.as_of);
            if work.is_some() {
                ways.retain(|one| outages.is_cut_off(one.own.cutoff));
            }
            for question in Question::ALL {
                let judged = judge(split.from, &question.duels(&ways), &measured, local);
                let head = format!(
                    "{head},{},{},{}",
                    station.point.id,
                    cell(factors.instrument),
                    work_name(*work)
                );
                trial(text, &head, (question, split), &factors, &ways, &judged);
            }
        }
    }
}

fn trial(
    text: &mut String,
    head: &str,
    (question, split): (Question, Split),
    factors: &Factors,
    ways: &[Ways],
    judged: &Judged,
) {
    let [method, control, sample] = question.names();
    let planned = ways.iter().filter(|one| question.is_about(one)).count();
    let [both_hut, both_station] = two_cells(factors.both);
    let _ = writeln!(
        text,
        "{head},{sample},{method},{control},{},{},{},{},{},{both_hut},{both_station},{planned},{}",
        split.until,
        split.from,
        factors.taught,
        number_cell(factors.local),
        number_cell(factors.remote),
        judged_cells(judged),
    );
}

fn two_cells(pair: Option<(f64, f64)>) -> [String; 2] {
    let (one, other) = pair.unzip();
    [number_cell(one), number_cell(other)]
}

/// From the number of the hours to the decision.
fn judged_cells(judged: &Judged) -> String {
    let [mae, mae_control] = two_cells(judged.mae);
    let [bias, bias_control] = two_cells(judged.bias);
    let [low, high] = two_cells(judged.interval);
    format!(
        "{},{},{},{},{mae},{bias},{mae_control},{bias_control},{},{low},{high},{},{},{}",
        judged.hours,
        judged.dates,
        judged.blocks,
        judged.spells,
        number_cell(judged.gain()),
        judged.missed.0,
        judged.missed.1,
        judged.decision,
    )
}

/// What the other stations could have done for a place without a sensor. Each of them
/// plays it in turn, then the whole valley does. Every way ends with a row about all.
fn transferred(
    text: &mut String,
    head: &str,
    (stations, columns): (&[Station], &[Column]),
    (lead, (span, split, local), cutoffs): Trial<'_>,
) {
    let places: Vec<Place<'_>> = (stations.iter().zip(columns))
        .map(|(station, column)| place(station, column))
        .collect();
    let mut table = Transfers {
        text,
        head: format!("{head},"),
        from: split.from,
        as_of: span.as_of,
        local,
    };
    let of = |withheld| regional(&places, withheld, lead, split, cutoffs, span.as_of);
    let single = places.iter().map(|one| Withheld::Station(one.id));
    let single: Vec<_> = single.flat_map(of).collect();
    let valley = of(Withheld::Valley(VALLEY));
    for (withheld, found) in [("station", single), ("valley", valley)] {
        let mut judged = Vec::new();
        for (place, found) in places.iter().zip(&found) {
            let taught = (Some(found.taught), found.factor);
            let row = (withheld, "regional", place);
            judged.push((place, table.row(row, taught, found.planned, &found.duels)));
        }
        table.conclusion((withheld, "regional"), &judged);
    }
    let Some((hut, others)) = places.split_first() else {
        return;
    };
    let found = others
        .iter()
        .map(|place| carried(hut.site, place.site, lead, split, cutoffs, span.as_of));
    let found: Vec<[Carried; 2]> = found.collect();
    for (number, part) in PARTS.into_iter().enumerate() {
        let method = format!("hut_{part}");
        let mut judged = Vec::new();
        for (place, found) in others.iter().zip(&found) {
            let Some(found) = found.get(number) else {
                continue;
            };
            let row = ("station", method.as_str(), place);
            let decision = table.row(row, (None, Some(part)), found.planned, &found.duels);
            judged.push((place, decision));
        }
        table.conclusion(("station", &method), &judged);
    }
}

fn place<'a>(station: &'a Station, column: &'a Column) -> Place<'a> {
    Place {
        id: &station.point.id,
        lat: station.point.location.lat,
        lon: station.point.location.lon,
        height_m: station.point.height_m,
        valley: Some(VALLEY),
        site: &column.site,
    }
}

struct Transfers<'a> {
    text: &'a mut String,
    head: String,
    from: UtcHour,
    as_of: UtcHour,
    local: UtcOffset,
}

impl Transfers<'_> {
    fn row(
        &mut self,
        (withheld, method, place): (&str, &str, &Place<'_>),
        (taught, factor): (Option<usize>, Option<f64>),
        planned: usize,
        duels: &[Duel],
    ) -> Decision {
        let measured = place.site.measured(self.as_of);
        let judged = judge(self.from, duels, &measured, self.local);
        let _ = writeln!(
            self.text,
            "{}{withheld},{method},{},{},{},{},{planned},{}",
            self.head,
            place.id,
            self.from,
            cell(taught),
            number_cell(factor),
            judged_cells(&judged),
        );
        judged.decision
    }

    fn conclusion(&mut self, (withheld, method): (&str, &str), judged: &[(&Place<'_>, Decision)]) {
        let empty = ",".repeat(17);
        let _ = writeln!(
            self.text,
            "{}{withheld},{method},all,{}{empty}{}",
            self.head,
            self.from,
            conclude(judged),
        );
    }
}

/// What was known about the last hours at the judged cutoffs. A measurement that came too
/// late still serves the comparison, without one nothing can be said but this.
fn coverage(
    head: &str,
    stations: &[Station],
    (span, split): (Span, Split),
    cutoffs: &[UtcHour],
) -> String {
    let mut text = "run_id,availability_mode,station,work,first_outage,n_outages,n_cutoffs,\
                    n_known,n_late,n_never\n"
        .to_owned();
    for (number, station) in stations.iter().enumerate() {
        for work in works() {
            // Only the hut is ever hidden on purpose.
            if number > 0 && work.is_some() {
                continue;
            }
            let outages = work.map_or(Outages::default(), |hours| {
                Outages::planned(hours, split.from, span.to)
            });
            let judged = cutoffs.iter().filter(|cutoff| {
                **cutoff >= split.from && (work.is_none() || outages.is_cut_off(**cutoff))
            });
            let mut counts = [0; 4];
            for cutoff in judged {
                counts[0] += 1;
                let Ok(last) = cutoff.checked_add(-1) else {
                    continue;
                };
                let known = station.truths.known(last, outages.known_at(*cutoff));
                counts[match (known, station.truths.known(last, span.as_of)) {
                    (Some(_), _) => 1,
                    (None, Some(_)) => 2,
                    (None, None) => 3,
                }] += 1;
            }
            let starts: Vec<_> = outages.starts().collect();
            let _ = writeln!(
                text,
                "{head},{},{},{},{},{}",
                station.point.id,
                work_name(work),
                cell(starts.first()),
                starts.len(),
                counts.map(|one| one.to_string()).join(","),
            );
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-12-29T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    #[test]
    fn t15_every_change_of_a_measurement_is_found() {
        // Measured at 5, corrected at 9:30 and withdrawn at 20.
        let at = |cutoff: UtcHour| {
            let (value, changed) = match cutoff.hours_since(hour(0)) {
                ..=9 => (Some(1.0), 6),
                10..=19 => (Some(2.0), 10),
                _ => (None, 20),
            };
            let measured = value.map(|value| Measured {
                observed_at: hour(5).start().into(),
                value,
                instrument: 1,
            });
            Ok((measured, Some(hour(changed))))
        };
        let of = |as_of: i64| {
            let found = versions(hour(5), hour(as_of), at).unwrap();
            let row = |one: &Version| {
                let value = one.measured.map(|one| one.value);
                (one.since.hours_since(hour(0)), value)
            };
            found.iter().map(row).collect::<Vec<_>>()
        };
        assert_eq!(of(30), [(20, None), (10, Some(2.0)), (6, Some(1.0))]);
        assert_eq!(of(19), [(10, Some(2.0)), (6, Some(1.0))]);
        assert_eq!(of(5), []);
        // Nothing was ever known.
        let found = versions(hour(5), hour(30), |_| Ok((None, None))).unwrap();
        assert_eq!(found.len(), 1);

        let ceil = |text: &str| ceil(text.parse().unwrap()).unwrap();
        assert_eq!(ceil("2026-12-29T09:00:00Z"), hour(9));
        assert_eq!(ceil("2026-12-29T09:00:00.000001Z"), hour(10));
    }
}

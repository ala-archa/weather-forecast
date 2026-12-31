//! Control points: where a forecast may be compared with measurements, and which of the
//! measurements may serve as the truth.
//!
//! A forecast is made for the position and the height of the point itself, nothing here is
//! moved to another height. Everything is calculated from what was known at a closed
//! cutoff, so the same cutoff always gives the same truth.

use std::collections::BTreeMap;
use std::fmt;

use super::isoc::{self, NoLabel, STREAMS, Site, station_label};
use super::label::{HUT, LabelError, MAX_OFFSET, around, hourly_label};
use super::wis2::{self, Amount, STATIONS, Station, WIS2, precipitation};
use crate::domain::{
    Gap, Interval, Quality, Reading, Sha256Digest, TimeError, UtcHour, UtcInstant,
};
use crate::geo::LonLat;
use crate::store::{KnownSample, KnownSeries, Received};

const DAY_S: i64 = 24 * 3600;
const DAY_NS: i128 = DAY_S as i128 * 1_000_000_000;

/// What can be compared so far. The wind waits for the heights of the anemometers and
/// the meaning of their gusts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    /// Of the air at an hour, in degrees Celsius.
    Temperature,
    /// Fallen within the whole interval, in millimetres.
    Water,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Instrument {
    Hut,
    Isoc(Site),
    Wis2(Station),
}

/// One station of one network with its own height.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlPoint {
    pub id: String,
    pub location: LonLat,
    /// Of the ground. How high above it the instrument stands is not known exactly.
    pub height_m: f64,
    instrument: Instrument,
}

/// Stations of two networks that stand side by side. They are two instruments, but the
/// weather there must not count twice.
const TOGETHER: [(&str, &str); 1] = [("isoc/Baitik", "wis2/0-417-0-38355")];

impl ControlPoint {
    pub fn hut(location: LonLat, height_m: f64) -> Self {
        Self {
            id: HUT.to_owned(),
            location,
            height_m,
            instrument: Instrument::Hut,
        }
    }

    fn at(id: String, site: Site, instrument: Instrument) -> Self {
        Self {
            id,
            location: LonLat {
                lon: site.longitude,
                lat: site.latitude,
            },
            height_m: site.height_m,
            instrument,
        }
    }

    /// Changes together with the position or the height: truths of different versions are
    /// not one series.
    pub fn version(&self) -> Sha256Digest {
        let LonLat { lon, lat } = self.location;
        Sha256Digest::of(format!("{lat} {lon} {}", self.height_m).as_bytes())
    }

    /// The hut has no gauge, and nobody knows the units of those of ISOC.
    pub fn measures(&self, measure: Measure) -> bool {
        match self.instrument {
            Instrument::Hut | Instrument::Isoc(_) => measure == Measure::Temperature,
            Instrument::Wis2(_) => true,
        }
    }

    /// The point that stands for this one when places are counted. It depends only on
    /// what the instruments can measure: a choice by the hour would mix two of them into
    /// one series.
    fn represented_by(&self, measure: Measure) -> &str {
        let first = TOGETHER.iter().find(|(_, second)| *second == self.id);
        match first {
            Some((first, _)) if measure == Measure::Temperature => first,
            _ => &self.id,
        }
    }
}

/// All points, the hut first.
pub fn control_points(hut: ControlPoint) -> Vec<ControlPoint> {
    let mut points = vec![hut];
    for stream in STREAMS {
        let id = format!("{}/{}", isoc::ISOC, stream.site.name);
        if points.iter().all(|one| one.id != id) {
            let instrument = Instrument::Isoc(stream.site);
            points.push(ControlPoint::at(id, stream.site, instrument));
        }
    }
    points.extend(STATIONS.iter().map(|one| {
        let id = format!("{WIS2}/{}", one.wigos);
        ControlPoint::at(id, one.site, Instrument::Wis2(*one))
    }));
    points
}

/// Why a measurement may not serve as the truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Refusal {
    NoSample,
    /// No approved series belongs to the hour.
    NoStream,
    /// Several measurements claim to be the same one.
    Ambiguous,
    Suspect,
    Invalid,
    ClockUnknown,
    /// Something may have fallen, but not a number of millimetres.
    Trace,
    /// A sum over an unknown time.
    NoLength,
    /// The same water is a part of another sum.
    Overlaps,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoSample => "no_sample",
            Self::NoStream => "no_stream",
            Self::Ambiguous => "ambiguous",
            Self::Suspect => "suspect",
            Self::Invalid => "invalid",
            Self::ClockUnknown => "clock_unknown",
            Self::Trace => "trace",
            Self::NoLength => "no_length",
            Self::Overlaps => "overlaps",
        })
    }
}

impl From<NoLabel> for Refusal {
    fn from(reason: NoLabel) -> Self {
        match reason {
            NoLabel::NoStream => Self::NoStream,
            NoLabel::AmbiguousStream => Self::Ambiguous,
            NoLabel::NoSample => Self::NoSample,
        }
    }
}

/// What a point says about one hour or one interval.
#[derive(Debug, Clone, PartialEq)]
pub struct Truth {
    pub point: String,
    pub version: Sha256Digest,
    /// Where the interval begins, absent for the temperature of an hour.
    pub since: Option<UtcInstant>,
    /// The hour or the end of the interval.
    pub until: UtcInstant,
    pub value: Result<f64, Refusal>,
    /// When it was measured, the hour of a temperature is not exactly that.
    pub observed_at: Option<UtcInstant>,
    /// When everything that the value depends on was available.
    pub ready_at: Option<UtcInstant>,
    /// Another point on the same spot stands for this one. The value is good for a
    /// comparison at the point itself, but is not one more witness.
    pub is_repeat: bool,
}

impl Truth {
    /// Exact time of a sum. A forecast of another one is not to be compared with it.
    pub fn window(&self) -> Option<Interval> {
        let whole = |time: UtcInstant| Some(time.second()).filter(|one| time == (*one).into());
        Interval::new(whole(self.since?)?, whole(self.until)?).ok()
    }

    /// The value, if it may be counted among those of other points.
    pub fn vote(&self) -> Option<f64> {
        self.value.ok().filter(|_| !self.is_repeat)
    }

    fn new(
        point: &ControlPoint,
        measure: Measure,
        until: UtcInstant,
        value: Result<f64, Refusal>,
    ) -> Self {
        Self {
            point: point.id.clone(),
            version: point.version(),
            since: None,
            until,
            value,
            observed_at: None,
            ready_at: None,
            is_repeat: point.represented_by(measure) != point.id,
        }
    }
}

/// The temperature of an hour at every point, one truth for each of them. Takes what was
/// known at the cutoff within `label_window`: the journal of the hut and the series of
/// both networks.
pub fn temperatures(
    hour: UtcHour,
    cutoff: UtcHour,
    points: &[ControlPoint],
    hut: &[Received],
    known: &KnownSeries,
) -> Result<Vec<Truth>, LabelError> {
    let time = hour.start().into();
    let (_, closes) = around(time, MAX_OFFSET)?;
    if closes > cutoff.start().into() {
        return Err(LabelError::WindowOpen(hour));
    }
    check_ready(known, cutoff)?;
    let of_point = |point: &ControlPoint| {
        let found = match point.instrument {
            Instrument::Hut => hourly_label(hour, cutoff, hut)?
                .map(|label| (label.temperature, label.observed_at, label.ready_at))
                .ok_or(Refusal::NoSample),
            Instrument::Isoc(site) => station_label(hour, cutoff, site.name, known, STREAMS)?
                .map(|label| (label.temperature, label.observed_at, label.ready_at))
                .map_err(Refusal::from),
            Instrument::Wis2(station) => reported_temperature(time, &station, known)
                .map(|(reading, one)| (reading, one.sample.observed_at, one.ready_at)),
        };
        let new = |value| Truth::new(point, Measure::Temperature, time, value);
        Ok(match found {
            Ok((reading, observed_at, ready_at)) => Truth {
                observed_at: Some(observed_at),
                ready_at: Some(ready_at),
                ..new(admitted(reading))
            },
            Err(refusal) => new(Err(refusal)),
        })
    };
    points.iter().map(of_point).collect()
}

/// Time of the reports that `waters` needs: the sums that overlap others end there.
pub fn water_window(
    (from, to): (UtcInstant, UtcInstant),
) -> Result<(UtcInstant, UtcInstant), TimeError> {
    Ok((from.shifted(-DAY_S)?, to.shifted(DAY_S)?))
}

/// Every sum of water that ends after `from` and not after `to`, in the order of points
/// and time. A report without a sum gives nothing: that is not a dry time.
///
/// Takes what was known at the cutoff within `water_window`.
pub fn waters(
    (from, to): (UtcInstant, UtcInstant),
    cutoff: UtcHour,
    points: &[ControlPoint],
    known: &KnownSeries,
) -> Result<Vec<Truth>, LabelError> {
    check_ready(known, cutoff)?;
    let mut truths = Vec::new();
    for point in points {
        let Instrument::Wis2(station) = point.instrument else {
            continue;
        };
        let sums = sums_of(point, &station, known);
        let judged = sums.iter().enumerate().map(|(number, sum)| {
            let others = sums
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != number);
            against(sum, others.map(|(_, other)| other))
        });
        let mut judged: Vec<_> = judged
            .filter(|sum| sum.until > from && sum.until <= to)
            .collect();
        judged.sort_by_key(|sum| (sum.until, sum.since));
        truths.extend(judged);
    }
    Ok(truths)
}

/// How much of the truth a point has given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Availability {
    pub usable: usize,
    /// How many of the usable ones repeat another point on the same spot.
    pub repeats: usize,
    /// Time covered by the usable sums, they never overlap.
    pub covered_ns: i128,
    pub refused: BTreeMap<Refusal, usize>,
}

/// Counts the truths of one measure by the point.
pub fn availability(truths: &[Truth]) -> BTreeMap<String, Availability> {
    let mut found = BTreeMap::<String, Availability>::new();
    for truth in truths {
        let of_point = found.entry(truth.point.clone()).or_default();
        match truth.value {
            Ok(_) => {
                of_point.usable += 1;
                of_point.repeats += usize::from(truth.is_repeat);
                of_point.covered_ns += length_ns(truth).unwrap_or_default();
            }
            Err(refusal) => *of_point.refused.entry(refusal).or_default() += 1,
        }
    }
    found
}

fn check_ready(known: &KnownSeries, cutoff: UtcHour) -> Result<(), LabelError> {
    let is_late = |one: &KnownSample| one.ready_at > cutoff.start().into();
    if known.values().flatten().any(is_late) {
        return Err(LabelError::AfterCutoff);
    }
    Ok(())
}

fn admitted(reading: Reading<f64>) -> Result<f64, Refusal> {
    match reading {
        Reading::Valid(value) => Ok(value),
        Reading::Suspect(_) => Err(Refusal::Suspect),
        Reading::Missing(Gap::Absent) => Err(Refusal::NoSample),
        Reading::Missing(Gap::Invalid) => Err(Refusal::Invalid),
        Reading::Missing(Gap::ClockUnknown) => Err(Refusal::ClockUnknown),
    }
}

/// The temperature of the report of exactly this hour.
fn reported_temperature<'a>(
    time: UtcInstant,
    station: &Station,
    known: &'a KnownSeries,
) -> Result<(Reading<f64>, &'a KnownSample), Refusal> {
    let mut found = known
        .iter()
        .filter(|(series, _)| {
            series.source.to_string() == WIS2
                && series.channel == station.wigos
                && series.field == wis2::AIR_TEMPERATURE
        })
        .flat_map(|(series, samples)| samples.iter().map(move |one| (series, one)))
        .filter(|(_, one)| one.sample.observed_at == time && one.sample.qc != Quality::Missing);
    let (series, one) = found.next().ok_or(Refusal::NoSample)?;
    if found.next().is_some() {
        return Err(Refusal::Ambiguous);
    }
    let reading = wis2::read(series, &one.sample).ok_or(Refusal::Invalid)?;
    Ok((reading, one))
}

/// All sums of a station, each judged only by itself. Those that were withdrawn too: they
/// tell since when another sum has been alone.
fn sums_of(point: &ControlPoint, station: &Station, known: &KnownSeries) -> Vec<Truth> {
    let ours = known
        .iter()
        .filter(|(series, _)| series.source.to_string() == WIS2 && series.channel == station.wigos);
    let samples = ours.flat_map(|(series, samples)| samples.iter().map(move |one| (series, one)));
    let truth = |(series, one): (_, &KnownSample)| {
        let reading = precipitation(series, &one.sample)?;
        let length = one.sample.since;
        let length = length.map(|since| one.sample.observed_at.nanos_since(since));
        let value = match reading {
            _ if one.sample.qc == Quality::Missing => Err(Refusal::NoSample),
            _ if length.is_none() => Err(Refusal::NoLength),
            // The neighbours of a longer one would not all be known.
            _ if length > Some(DAY_NS) => Err(Refusal::Invalid),
            Reading::Valid(Amount::Millimetres(amount)) => Ok(amount),
            Reading::Valid(Amount::Trace | Amount::ZeroOrTrace) => Err(Refusal::Trace),
            Reading::Suspect(_) => Err(Refusal::Suspect),
            Reading::Missing(_) => Err(Refusal::Invalid),
        };
        Some(Truth {
            since: one.sample.since,
            observed_at: Some(one.sample.observed_at),
            ready_at: Some(one.ready_at),
            ..Truth::new(point, Measure::Water, one.sample.observed_at, value)
        })
    };
    samples.filter_map(truth).collect()
}

fn length_ns(truth: &Truth) -> Option<i128> {
    Some(truth.until.nanos_since(truth.since?))
}

/// Refuses a sum whose water is a part of another one. The longer sum stays, of two equal
/// ones the earlier. This depends only on the neighbours and not on where the caller has
/// begun.
fn against<'a>(sum: &Truth, others: impl Iterator<Item = &'a Truth>) -> Truth {
    let mut judged = sum.clone();
    for other in others {
        let (Some(since), Some(other_since)) = (sum.since, other.since) else {
            continue;
        };
        if other_since >= sum.until || since >= other.until {
            continue;
        }
        judged.ready_at = judged.ready_at.max(other.ready_at);
        if sum.value.is_err() || other.value.is_err() {
            continue;
        }
        let rank = |one: &Truth| (length_ns(one), std::cmp::Reverse(one.until));
        if (since, sum.until) == (other_since, other.until) {
            judged.value = Err(Refusal::Ambiguous);
        } else if rank(other) > rank(sum) && judged.value.is_ok() {
            judged.value = Err(Refusal::Overlaps);
        }
    }
    judged
}

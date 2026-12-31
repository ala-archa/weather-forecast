//! Trials with the errors at other stations on the tables of the addendum, by the rules of
//! `reports/57-protocol.md`. The arrivals there are assumed and there is only one mix, so
//! nothing here can prove a gain.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;

use ala::core::stations::{
    Decision, Judged, LEADS, Measured, Place, Site, Split, Told, Version, Withheld, judge, regional,
};
use ala::domain::{Sha256Digest, UtcHour, UtcInstant, UtcSecond};
use ala::geo::LonLat;
use ala::ingest::{ControlPoint, control_points};

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-spec-v1.2-temperature-addendum/reference"
);
/// Stands for the measurements that the tables do not have. It is far from any cold, so
/// that nothing is said about it.
const UNKNOWN_C: f64 = 100.0;

fn table(name: &str) -> Vec<Vec<String>> {
    let text = fs::read_to_string(format!("{DIR}/{name}")).unwrap();
    let rows = text.lines().skip(1);
    rows.map(|line| line.split(',').map(str::to_owned).collect())
        .collect()
}

fn hour(text: &str) -> UtcHour {
    text.parse().unwrap()
}

/// The hut, Golubin, Big Ala-Archa and Adygene.
struct Archive {
    sites: [Site; 4],
    /// Hours of the table.
    hours: Vec<UtcHour>,
    as_of: UtcHour,
}

impl Archive {
    /// The archive has one forecast for an hour, made a day before: it stands for all
    /// leads. A measurement is known at the first cutoff after its hour.
    fn read() -> Self {
        let mut hut = BTreeMap::new();
        for row in table("days.csv").into_iter().filter(|row| row[1] == "1") {
            let time = UtcSecond::from_unix(row[0].parse::<i64>().unwrap() * 3600).unwrap();
            if let Ok(value) = row[2].parse::<f64>() {
                hut.insert(UtcHour::try_from(time).unwrap(), value);
            }
        }
        let mut sites: [Site; 4] = Default::default();
        let mut hours = Vec::new();
        for row in table("adapters/trio_d1_errors.csv") {
            let valid = hour(&row[0]);
            hours.push(valid);
            for (number, site) in sites.iter_mut().enumerate() {
                let error: f64 = row[2 + number].parse().unwrap();
                let value = if number == 0 { hut[&valid] } else { UNKNOWN_C };
                let told = Told {
                    frozen_at: UtcInstant::from(valid.checked_add(-24).unwrap().start()),
                    value: value + error,
                    series: Sha256Digest::of(b"Trio D1"),
                };
                for lead in LEADS {
                    site.tell(lead, valid, told);
                }
                let is_second = number == 1 && row[1] == "ws1";
                let version = Version {
                    since: valid.checked_add(1).unwrap(),
                    measured: Some(Measured {
                        observed_at: valid.start().into(),
                        value,
                        instrument: if is_second { 2 } else { 1 },
                    }),
                };
                site.learn(valid, version);
            }
        }
        let as_of = hours.last().unwrap().checked_add(1).unwrap();
        Self {
            sites,
            hours,
            as_of,
        }
    }

    fn points() -> Vec<ControlPoint> {
        let hut = LonLat {
            lon: 74.528937,
            lat: 42.53494,
        };
        let mut points = control_points(ControlPoint::hut(hut, 3370.0));
        points.truncate(4);
        points
    }

    fn places<'a>(&'a self, points: &'a [ControlPoint]) -> Vec<Place<'a>> {
        let ids: Vec<_> = points.iter().map(|one| one.id.as_str()).collect();
        let columns = ["hut", "isoc/Golubin", "isoc/Big Ala-Archa", "isoc/Adygene"];
        assert_eq!(ids, columns);
        let place = |(point, site): (&'a ControlPoint, &'a Site)| Place {
            id: &point.id,
            lat: point.location.lat,
            lon: point.location.lon,
            height_m: point.height_m,
            valley: Some("Ala-Archa"),
            site,
        };
        points.iter().zip(&self.sites).map(place).collect()
    }

    fn split() -> Split {
        Split::at(hour("2026-10-08T00:00:00Z")).unwrap()
    }

    /// All hours from the first one, a gap of the table too.
    fn cutoffs(&self) -> Vec<UtcHour> {
        let first = self.hours[0];
        let count = u32::try_from(self.as_of.hours_since(first)).unwrap();
        first.range(count).unwrap().collect()
    }
}

#[test]
fn t15_regional_errors_at_withheld_stations() {
    let archive = Archive::read();
    let points = Archive::points();
    let (places, split) = (archive.places(&points), Archive::split());
    assert_eq!(split.from, hour("2026-10-12T00:00:00Z"));
    let cutoffs = archive.cutoffs();
    let mut found: Vec<Judged> = Vec::new();
    for place in &places {
        let measured = place.site.measured(archive.as_of);
        for lead in LEADS {
            let withheld = Withheld::Station(place.id);
            let of = regional(&places, withheld, lead, split, &cutoffs, archive.as_of);
            assert_eq!(of.len(), 1);
            let judged = judge(split.from, &of[0].duels, &measured);
            assert!(of[0].factor.unwrap() > 0.0);
            assert_eq!(judged.decision, Decision::Insufficient);
            // The error of the model is common to the stations, and so is its removal.
            assert!(judged.gain().unwrap() < 0.0);
            found.push(judged);
        }
    }
    let mae = |judged: &Judged| {
        let (method, control) = judged.mae.unwrap();
        [method, control].map(|one| (one * 1000.0).round() / 1000.0)
    };
    let hut: Vec<_> = found[..5].iter().map(mae).collect();
    let expected = [
        [1.636, 2.328],
        [1.550, 2.320],
        [1.729, 2.327],
        [2.117, 2.348],
        [1.763, 2.429],
    ];
    assert_eq!(hut, expected);
    // At the hut the same correction hides the cold, elsewhere the cold is not known.
    let missed: Vec<_> = found[..5].iter().map(|one| one.missed).collect();
    assert_eq!(missed, [(32, 1), (25, 1), (5, 1), (2, 1), (29, 1)]);
    let hours: Vec<_> = found[..5]
        .iter()
        .map(|one| (one.hours, one.dates))
        .collect();
    assert_eq!(
        hours,
        [(543, 25), (534, 25), (521, 25), (506, 25), (490, 23)]
    );
    // Only these cannot be told from no gain at all.
    let is_unsure = |one: &Judged| one.interval.unwrap().1 >= 0.0;
    assert_eq!(found[5..15].iter().filter(|one| is_unsure(one)).count(), 0);
    assert!(found[15..].iter().filter(|one| is_unsure(one)).count() > 0);
    // All of them are in one valley, there is nobody to learn from without it.
    for of in regional(
        &places,
        Withheld::Valley("Ala-Archa"),
        3,
        split,
        &cutoffs,
        archive.as_of,
    ) {
        assert_eq!((of.factor, of.duels.len()), (None, 0));
    }
}

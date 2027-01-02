//! Trials with the errors at other stations on the tables of the addendum, by the rules of
//! `reports/57-protocol.md`. The arrivals there are assumed and there is only one mix, so
//! nothing here can prove a gain.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;

use ala::core::stations::{
    Decision, Hourly, Judged, LEADS, Measured, OUTAGES_H, Outages, Own, Place, Question, Site,
    Split, Told, Version, Ways, Withheld, carried, conclude, daily_change, judge, learn, own,
    regional, relation, ways, without_cycle,
};
use ala::domain::{Sha256Digest, UtcHour, UtcInstant, UtcOffset, UtcSecond};
use ala::geo::LonLat;
use ala::ingest::{ControlPoint, control_points};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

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
            let judged = judge(split.from, &of[0].duels, &measured, BISHKEK);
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

/// Errors of a station by its instrument.
fn errors(site: &Site, as_of: UtcHour) -> Vec<Hourly> {
    let found = site.errors(1, as_of).into_values();
    found.map(|(errors, _)| errors).collect()
}

#[test]
fn t15_errors_of_the_stations_are_related() {
    let archive = Archive::read();
    let [hut, golubin, big, adygene] = archive.sites.each_ref().map(|site| {
        let of = errors(site, archive.as_of);
        let whole: Hourly = of
            .iter()
            .flatten()
            .map(|(hour, one)| (*hour, *one))
            .collect();
        (of, whole)
    });
    let r = |one: &Hourly, other: &Hourly| {
        let found = relation(one, other);
        (found.hours, found.r.unwrap())
    };
    let near = |(hours, r): (usize, f64), expected: (usize, f64)| {
        assert_eq!(hours, expected.0);
        assert!((r - expected.1).abs() < 1e-6, "{r} is not {}", expected.1);
    };
    near(r(&hut.1, &golubin.1), (1278, 0.179527));
    near(r(&hut.1, &golubin.0[0]), (953, 0.001220));
    near(r(&hut.1, &golubin.0[1]), (325, 0.398327));
    let of_hut = [&golubin, &big, &adygene].map(|one| r(&hut.1, &one.1).1);
    let of_others = [(&golubin, &big), (&golubin, &adygene), (&big, &adygene)];
    let of_others = of_others.map(|(one, other)| r(&one.1, &other.1).1);
    let round = |one: f64| (one * 1000.0).round() / 1000.0;
    assert_eq!(of_hut.map(round), [0.180, 0.242, 0.172]);
    assert_eq!(of_others.map(round), [0.751, 0.860, 0.659]);

    // Neither the common seasons nor the slow weather are the reason of the relation.
    let changed = |change: fn(&Hourly) -> Hourly| {
        let hut = change(&hut.1);
        [&golubin, &big, &adygene].map(|one| {
            let found = relation(&hut, &change(&one.1));
            (
                found.hours,
                round(found.r.unwrap()),
                found.interval.unwrap(),
            )
        })
    };
    let of = |found: [(usize, f64, (f64, f64)); 3]| found.map(|(hours, r, _)| (hours, r));
    let daily = [(1161, 0.356), (1161, 0.388), (1161, 0.365)];
    assert_eq!(of(changed(daily_change)), daily);
    let cycle = [(1278, 0.295), (1278, 0.342), (1278, 0.323)];
    assert_eq!(of(changed(|values| without_cycle(values, BISHKEK))), cycle);
    // Without any change two of the three may as well be zero.
    let low = changed(Hourly::clone).map(|(.., (low, _))| low > 0.0);
    assert_eq!(low, [false, true, false]);
}

/// The nearest measurement is 14 minutes away from the hour there.
#[test]
fn t15_matching_of_big_ala_archa_does_not_make_the_relation() {
    let archive = Archive::read();
    let hut = errors(&archive.sites[0], archive.as_of).remove(0);
    let mut nearest = errors(&archive.sites[2], archive.as_of).remove(0);
    let mut between = Hourly::new();
    for row in table("adapters/big_hourly.csv") {
        let hour = hour(&row[0]);
        if let (Some(error), Ok(line)) = (nearest.get(&hour), row[7].parse::<f64>()) {
            between.insert(hour, error + row[1].parse::<f64>().unwrap() - line);
        }
    }
    nearest.retain(|hour, _| between.contains_key(hour));
    let of = |errors: &Hourly| {
        let found = relation(&hut, errors);
        let sum: f64 = errors.values().map(|one| one.abs()).sum();
        let mae = sum / errors.len() as f64;
        (
            found.hours,
            [found.r.unwrap(), mae].map(|one| (one * 1000.0).round()),
        )
    };
    assert_eq!(of(&nearest), (1263, [244.0, 2381.0]));
    assert_eq!(of(&between), (1263, [248.0, 2351.0]));
}

/// Trial of one neighbour with the usual work and with the hut cut off for so long.
fn tried(
    archive: &Archive,
    near: usize,
    lead: u32,
    outage: Option<u32>,
) -> (Option<u32>, Vec<Ways>) {
    let split = Archive::split();
    let (hut, near) = (&archive.sites[0], &archive.sites[near]);
    let cutoffs = archive.cutoffs();
    let usual: Vec<Own> = own(hut, lead, &cutoffs, &Outages::default());
    let factors = learn(hut, near, &usual, split);
    let outages = outage.map(|hours| Outages::planned(hours, split.from, archive.as_of));
    let rows = outages
        .as_ref()
        .map_or(usual, |outages| own(hut, lead, &cutoffs, outages));
    let mut found = ways((hut, near), &rows, &factors, split, archive.as_of);
    if let Some(outages) = outages {
        found.retain(|one| outages.is_cut_off(one.own.cutoff));
    }
    (factors.instrument, found)
}

/// In thousandths of a degree, with the cold hours that were missed.
fn numbers(judged: &Judged) -> ([f64; 2], (usize, usize)) {
    let (method, control) = judged.mae.unwrap();
    let mae = [method, control].map(|one| (one * 1000.0).round());
    (mae, judged.missed)
}

#[test]
fn t15_neighbour_beside_the_hut_wins_nothing() {
    let archive = Archive::read();
    let measured = archive.sites[0].measured(archive.as_of);
    let from = Archive::split().from;
    let of = |near: usize, question: Question| {
        LEADS.map(|lead| {
            let (instrument, ways) = tried(&archive, near, lead, None);
            // Golubin has taught only with the instrument that was replaced since.
            assert_eq!(instrument, Some(1));
            judge(from, &question.duels(&ways), &measured, BISHKEK)
        })
    };
    use Decision::{Insufficient, Worse};
    let decisions = |near: usize| of(near, Question::BothOverLocal).map(|one| one.decision);
    assert_eq!(decisions(1), [Worse, Worse, Worse, Worse, Insufficient]);
    assert_eq!(decisions(2), [Insufficient; 5]);
    let adygene = [
        Insufficient,
        Worse,
        Insufficient,
        Insufficient,
        Insufficient,
    ];
    assert_eq!(decisions(3), adygene);

    let golubin = of(1, Question::BothOverLocal);
    assert_eq!(golubin.map(|one| (one.dates, one.blocks))[0], (10, 2));
    let big = of(2, Question::BothOverLocal);
    let expected = [
        ([1722.0, 1610.0], (2, 2)),
        ([1740.0, 1717.0], (3, 3)),
        ([1707.0, 1765.0], (2, 2)),
        ([1716.0, 1808.0], (3, 4)),
        ([2016.0, 1725.0], (3, 2)),
    ];
    assert_eq!(big.each_ref().map(numbers), expected);
    // The gain in the middle is paid for with the cold hours.
    let adygene = of(3, Question::BothOverLocal);
    let expected = [
        ([1750.0, 1610.0], (2, 2)),
        ([1751.0, 1717.0], (3, 3)),
        ([1584.0, 1765.0], (3, 2)),
        ([1547.0, 1808.0], (19, 4)),
        ([1904.0, 1725.0], (2, 2)),
    ];
    assert_eq!(adygene.each_ref().map(numbers), expected);
    // The hut itself has not proved anything either.
    let local = of(2, Question::LocalOverControl);
    assert!(local.iter().all(|one| one.decision == Insufficient));
    assert!(local.iter().all(|one| one.interval.unwrap().1 > 0.0));
}

#[test]
fn t15_neighbour_instead_of_the_hut_is_not_proved() {
    let archive = Archive::read();
    let measured = archive.sites[0].measured(archive.as_of);
    let from = Archive::split().from;
    let of = |near: usize, outage: u32| {
        LEADS.map(|lead| {
            let (_, ways) = tried(&archive, near, lead, Some(outage));
            assert!(ways.iter().all(|one| one.own.cutoff > from));
            judge(
                from,
                &Question::RemoteOverControl.duels(&ways),
                &measured,
                BISHKEK,
            )
        })
    };
    for near in 1..4 {
        for outage in OUTAGES_H {
            for judged in of(near, outage) {
                assert_ne!(judged.decision, Decision::Passed);
                assert!(judged.dates < 30 && judged.spells < 30);
            }
        }
    }
    // Two days without the hut and Adygene instead of it.
    let expected = [
        ([1534.0, 1738.0], (0, 0)),
        ([1519.0, 1739.0], (0, 0)),
        ([1481.0, 1777.0], (2, 0)),
        ([1516.0, 1877.0], (5, 0)),
        ([2150.0, 2293.0], (0, 0)),
    ];
    assert_eq!(of(3, 48).each_ref().map(numbers), expected);
}

#[test]
fn t15_usual_error_of_the_hut_does_not_suit_all_stations() {
    let archive = Archive::read();
    let points = Archive::points();
    let places = archive.places(&points);
    let (split, cutoffs) = (Archive::split(), archive.cutoffs());
    let mae = LEADS.map(|lead| {
        [0, 1].map(|part| {
            let of = |place: &Place<'_>| {
                let hut = places[0].site;
                let found = carried(hut, place.site, lead, split, &cutoffs, archive.as_of);
                let measured = place.site.measured(archive.as_of);
                judge(split.from, &found[part].duels, &measured, BISHKEK)
            };
            let judged: Vec<Judged> = places[1..].iter().map(of).collect();
            let dates = if lead == 24 { 10 } else { 11 };
            assert!(
                judged
                    .iter()
                    .all(|one| (one.dates, one.blocks) == (dates, 2))
            );
            let decisions: Vec<_> = judged.iter().map(|one| one.decision).collect();
            let decisions: Vec<_> = places[1..].iter().zip(decisions).collect();
            assert_eq!(conclude(&decisions), Decision::Insufficient);
            judged.iter().map(|one| numbers(one).0).collect::<Vec<_>>()
        })
    });
    let [half, whole] = &mae[1];
    assert_eq!(
        *half,
        [[1678.0, 2367.0], [1595.0, 1977.0], [1120.0, 1250.0]]
    );
    assert_eq!(
        *whole,
        [[1327.0, 2367.0], [1601.0, 1977.0], [1499.0, 1250.0]]
    );
    // The whole error is too much for Adygene at every lead, the half for nobody.
    let is_worse = |[method, control]: &[f64; 2]| method > control;
    for [half, whole] in &mae {
        assert_eq!(half.iter().filter(|one| is_worse(one)).count(), 0);
        let worse: Vec<_> = whole.iter().map(is_worse).collect();
        assert_eq!(worse, [false, false, true]);
    }
}

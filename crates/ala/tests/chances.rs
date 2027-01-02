//! Shares of the members with wind, cold and water: J12 of the addendum about whole
//! outings.

#![allow(clippy::unwrap_used)]

use ala::core::{Chances, EventLimits, MEMBERS, Outing, Sample, Samples, Votes, Window};
use ala::domain::{Interval, UtcHour, UtcOffset, UtcSecond};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

/// Those of the specification and of its archive.
const LIMITS: EventLimits = EventLimits {
    min_gust_ms: 15.0,
    max_cold_c: -10.0,
    min_water_mm: 1.0,
};
const COUNT: usize = MEMBERS as usize;

/// One member during twelve hours: the edges and the blocks between them.
#[derive(Debug, Clone, Copy)]
struct Member {
    temperature: [f64; 5],
    gust: [f64; 4],
    water: [f64; 4],
}

const CALM: Member = Member {
    temperature: [0.0; 5],
    gust: [5.0; 4],
    water: [0.0; 4],
};

fn day() -> Window {
    let cutoff: UtcHour = "2026-11-16T12:00:00Z".parse().unwrap();
    Window::after(cutoff, BISHKEK, 1, 6, 12).unwrap()
}

fn outing(members: &[Member]) -> Outing {
    outing_in(day(), members)
}

/// The members have values for the day, the window may be a part of it.
fn outing_in(window: Window, members: &[Member]) -> Outing {
    fn sample<T>(member: usize, time: T, value: f64) -> Sample<(), T> {
        Sample {
            origin: (),
            member: u8::try_from(member).ok(),
            time,
            value,
        }
    }
    let moments: Vec<UtcSecond> = day().moments();
    let blocks: Vec<Interval> = day().blocks();
    let mut samples = Samples {
        temperature: Vec::new(),
        gust: Vec::new(),
        water: Vec::new(),
    };
    for (number, member) in members.iter().enumerate() {
        for (&time, value) in moments.iter().zip(member.temperature) {
            samples.temperature.push(sample(number, time, value));
        }
        for ((&block, gust), water) in blocks.iter().zip(member.gust).zip(member.water) {
            samples.gust.push(sample(number, block, gust));
            samples.water.push(sample(number, block, water));
        }
    }
    Outing::new(window, &(), &samples)
}

fn counts(chances: &Chances) -> [Option<u8>; 11] {
    [
        chances.wind,
        chances.cold,
        chances.wet,
        chances.wind_or_cold,
        chances.wind_and_cold,
        chances.wind_and_cold_in_a_block,
        chances.wind_and_wet,
        chances.cold_and_wet,
        chances.any,
        chances.two,
        chances.three,
    ]
    .map(|votes| votes.map(Votes::count))
}

/// The control count in the same order. It shares nothing with the code under test: all
/// four blocks and all five edges are written out.
fn control(members: &[Member]) -> [Option<u8>; 11] {
    let mut totals = [0; 11];
    for Member {
        temperature: [a, b, c, d, e],
        gust: [p, q, r, s],
        water: [x, y, z, v],
    } in members
    {
        let wind = p.max(*q).max(*r).max(*s) >= 15.0;
        let cold = a.min(*b).min(*c).min(*d).min(*e) <= -10.0;
        let wet = x + y + z + v >= 1.0;
        let together = (*p >= 15.0 && a.min(*b) <= -10.0)
            || (*q >= 15.0 && b.min(*c) <= -10.0)
            || (*r >= 15.0 && c.min(*d) <= -10.0)
            || (*s >= 15.0 && d.min(*e) <= -10.0);
        let factors = i32::from(wind) + i32::from(cold) + i32::from(wet);
        let events = [
            wind,
            cold,
            wet,
            wind || cold,
            wind && cold,
            together,
            wind && wet,
            cold && wet,
            factors > 0,
            factors > 1,
            factors > 2,
        ];
        for (total, event) in totals.iter_mut().zip(events) {
            *total += u8::from(event);
        }
    }
    totals.map(Some)
}

/// The two members of the specification: the first has all three, the wind in the morning
/// and the cold at the last edge, the second only an evening gust.
fn example() -> [Member; COUNT] {
    let mut members = [CALM; COUNT];
    members[0] = Member {
        temperature: [0.0, 0.0, 0.0, 0.0, -10.0],
        gust: [15.0, 5.0, 5.0, 5.0],
        water: [0.25; 4],
    };
    members[1].gust[3] = 15.0;
    members
}

#[test]
fn events_meet_inside_of_a_member() {
    let mut members = example();
    let chances = Chances::of(&outing(&members), LIMITS);
    let expected = [2, 1, 1, 2, 1, 0, 1, 1, 2, 1, 1].map(Some);
    assert_eq!(counts(&chances), expected);
    assert_eq!(control(&members), expected);
    assert_eq!(chances.any.unwrap().share(), 2.0 / 51.0);

    // An evening gust of the first member comes together with its cold.
    members[0].gust[3] = 15.0;
    let chances = Chances::of(&outing(&members), LIMITS);
    assert_eq!(chances.wind_and_cold_in_a_block.map(Votes::count), Some(1));
    assert_eq!(chances.wind_and_cold.map(Votes::count), Some(1));

    // Both are possible, but not in one member.
    let mut members = example();
    members[0].temperature = CALM.temperature;
    members[1].temperature[4] = -10.0;
    members[1].gust = CALM.gust;
    members[0].water = CALM.water;
    let chances = Chances::of(&outing(&members), LIMITS);
    let expected = [1, 1, 0, 2, 0, 0, 0, 0, 2, 0, 0].map(Some);
    assert_eq!(counts(&chances), expected);
}

#[test]
fn every_block_and_both_its_edges_count() {
    for block in 0..4 {
        for edge in 0..5 {
            let mut members = [CALM; COUNT];
            // The last member, so that nobody is left out.
            members[50].gust[block] = 15.0;
            members[50].temperature[edge] = -10.0;
            let chances = Chances::of(&outing(&members), LIMITS);
            let is_together = edge == block || edge == block + 1;
            assert_eq!(
                chances.wind_and_cold_in_a_block.map(Votes::count),
                Some(u8::from(is_together)),
                "block {block}, edge {edge}"
            );
            assert_eq!(chances.wind_and_cold.map(Votes::count), Some(1));
        }
    }
    // The thresholds themselves count, and what is next to them does not.
    let mut members = [CALM; COUNT];
    members[0].gust[1] = 15.0_f64.next_down();
    members[1].temperature[2] = (-10.0_f64).next_up();
    members[2].water = [0.25, 0.25, 0.25, 0.249_999];
    let chances = Chances::of(&outing(&members), LIMITS);
    assert_eq!(counts(&chances), [Some(0); 11]);
}

#[test]
fn counts_agree_with_the_control_and_keep_their_order() {
    // A fixed sequence of numbers, those of the neighbours do not resemble each other.
    let mut state = 20_261_116_u64;
    let mut pick = |values: &[f64]| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        values[usize::try_from(state >> 33).unwrap() % values.len()]
    };
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..200 {
        let members: Vec<Member> = (0..COUNT)
            .map(|_| Member {
                temperature: [0; 5].map(|_| pick(&[-3.0, -9.99, -9.0, -8.0, -10.0, -14.0])),
                gust: [0; 4].map(|_| pick(&[3.0, 14.99, 9.0, 8.0, 15.0, 7.0])),
                water: [0; 4].map(|_| pick(&[0.0, 0.0, 0.25, 0.5, 0.1])),
            })
            .collect();
        let chances = Chances::of(&outing(&members), LIMITS);
        assert_eq!(counts(&chances), control(&members));
        let [
            wind,
            cold,
            wet,
            w_or_c,
            w_and_c,
            block,
            _,
            _,
            any,
            two,
            three,
        ] = counts(&chances).map(Option::unwrap);
        assert!(three <= two && two <= any && any <= MEMBERS);
        assert!(block <= w_and_c && w_and_c <= w_or_c && w_or_c <= any);
        assert_eq!(any + two + three, wind + cold + wet);
        assert_eq!(w_or_c + w_and_c, wind + cold);
        seen.insert(counts(&chances));
    }
    assert!(seen.len() > 100);
}

#[test]
fn unknown_wind_is_not_calm() {
    let mut members = example();
    // Not a number and an impossible one.
    for wrong in [f64::NAN, f64::INFINITY, -0.1] {
        members[30].gust[2] = wrong;
        let chances = Chances::of(&outing(&members), LIMITS);
        let mut expected = [None; 11];
        // Cold, water and both of them.
        (expected[1], expected[2], expected[7]) = (Some(1), Some(1), Some(1));
        assert_eq!(counts(&chances), expected, "{wrong}");
    }

    // A negative amount does not make up for the others.
    let mut members = example();
    members[0].water = [2.0, -0.1, 0.0, 0.0];
    let chances = Chances::of(&outing(&members), LIMITS);
    let expected = [2, 1, 0, 2, 1, 0].map(Some);
    let mut expected = [expected.to_vec(), vec![None; 5]].concat();
    expected[2] = None;
    assert_eq!(counts(&chances).to_vec(), expected);

    let mut members = example();
    members[7].temperature[0] = f64::NAN;
    let chances = Chances::of(&outing(&members), LIMITS);
    let known = [chances.wind, chances.wet, chances.wind_and_wet];
    assert_eq!(known.map(|one| one.map(Votes::count)), [2, 1, 1].map(Some));
    assert_eq!((chances.cold, chances.any), (None, None));

    // Without one member there are no shares at all.
    let chances = Chances::of(&outing(&example()[..50]), LIMITS);
    assert_eq!(counts(&chances), [None; 11]);
}

#[test]
fn part_of_the_day_has_its_own_events() {
    let cutoff: UtcHour = "2026-11-16T12:00:00Z".parse().unwrap();
    let part = |start| Window::after(cutoff, BISHKEK, 1, start, 6).unwrap();
    let mut members = example();
    // Enough for the day, too little for each half of it.
    members[1].water = [0.0, 0.5, 0.5, 0.0];
    let of = |window| counts(&Chances::of(&outing_in(window, &members), LIMITS));
    assert_eq!(of(day())[..3], [2, 1, 2].map(Some));
    let (morning, evening) = (of(part(6)), of(part(12)));
    assert_eq!(morning[..6], [1, 0, 0, 1, 0, 0].map(Some));
    assert_eq!(evening[..6], [1, 1, 0, 2, 0, 0].map(Some));
}

/// The same members under other limits.
#[test]
fn limit_of_the_cold_is_that_of_the_caller() {
    let mut members = [CALM; COUNT];
    members[0].temperature[2] = -10.0;
    members[1].temperature[2] = (-20.0_f64).next_up();
    members[2].temperature[2] = -20.0;
    for member in &mut members[..3] {
        member.gust[1] = 15.0;
    }
    let outing = outing(&members);
    for (max_cold_c, expected) in [(-10.0, 3), (-20.0, 1)] {
        let limits = EventLimits {
            max_cold_c,
            ..LIMITS
        };
        let found = Chances::of(&outing, limits);
        let cold = [
            found.cold,
            found.wind_and_cold,
            found.wind_and_cold_in_a_block,
        ];
        assert_eq!(cold.map(|one| one.map(Votes::count)), [Some(expected); 3]);
    }
}

#[test]
fn limits_of_the_wind_and_the_water_are_those_of_the_caller() {
    let mut members = [CALM; COUNT];
    members[0].gust[2] = 12.5;
    members[1].gust[2] = 12.5_f64.next_down();
    members[2].gust[2] = 15.0;
    members[3].water = [0.0, 0.25, 0.25, 0.0];
    members[4].water = [0.25; 4];
    let outing = outing(&members);
    let counted = |limits| {
        let found = Chances::of(&outing, limits);
        [found.wind, found.wet, found.any].map(|one| one.map(Votes::count))
    };
    assert_eq!(counted(LIMITS), [1, 1, 2].map(Some));
    let wind = EventLimits {
        min_gust_ms: 12.5,
        ..LIMITS
    };
    assert_eq!(counted(wind), [2, 1, 3].map(Some));
    let water = EventLimits {
        min_water_mm: 0.5,
        ..LIMITS
    };
    assert_eq!(counted(water), [1, 2, 3].map(Some));
}

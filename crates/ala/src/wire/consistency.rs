use thiserror::Error;

use super::{Hour, HourField, PlaneField, Static, StaticField};
use crate::domain::{Flags, Mode, Phase, SnowState};
use crate::geo::{Cell, Grid};

/// Values of one cell that contradict each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("{rule} at [{}, {}]", cell.row(), cell.col())]
pub struct InconsistentCell {
    pub rule: &'static str,
    pub cell: Cell,
}

/// Checks the rules that connect the fields of an hour with each other.
pub(super) fn check_hour(
    mode: Mode,
    terrain: &Static,
    hour: &Hour,
) -> Result<(), InconsistentCell> {
    for cell in Grid::cells() {
        let has_height = terrain.stored(StaticField::Height, cell).is_some();
        if let Some(rule) = broken_rule(mode, has_height, |field| hour.stored(field, cell)) {
            return Err(InconsistentCell { rule, cell });
        }
    }
    Ok(())
}

fn broken_rule(
    mode: Mode,
    has_height: bool,
    get: impl Fn(HourField) -> Option<i16>,
) -> Option<&'static str> {
    if !has_height {
        let empty = HourField::ALL.iter().all(|&field| get(field).is_none());
        return (!empty).then_some("values without a height");
    }
    let Some(flags) = get(HourField::Flags) else {
        return Some("no flags");
    };
    let synthetic = flags & Flags::SYNTHETIC.code() != 0;
    if synthetic != (mode == Mode::Synthetic) {
        return Some("synthetic flag of another mode");
    }

    let state = get(HourField::SnowState);
    let found = state == Some(SnowState::Found.code());
    if get(HourField::Snowline).is_some() != found {
        return Some("snow line does not match its state");
    }
    let phase = get(HourField::Phase);
    let dry = phase == Some(Phase::Dry.code());
    if dry != (state == Some(SnowState::Dry.code())) {
        return Some("dry phase does not match the snow state");
    }
    if let (Some(water), Some(_)) = (get(HourField::Precip), phase)
        && dry != (water == 0)
    {
        return Some("dry phase does not match the precipitation");
    }

    if let (Some(gust), Some(u), Some(v)) = (
        get(HourField::Gust),
        get(HourField::U10),
        get(HourField::V10),
    ) {
        let [gust, u, v] = [gust, u, v].map(i64::from);
        // One stored unit, 0.1 m/s, covers the rounding of the three numbers.
        if (gust + 1).pow(2) < u.pow(2) + v.pow(2) {
            return Some("gust is below the wind speed");
        }
    }
    if let (Some(low), Some(high)) = (get(HourField::TP10), get(HourField::TP90))
        && low > high
    {
        return Some("temperature quantiles are swapped");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rule broken by a snowy cell after replacing some of its values.
    fn broken(mode: Mode, has_height: bool, changes: &[(HourField, Option<i16>)]) -> bool {
        broken_rule(mode, has_height, |field| {
            if let Some((_, value)) = changes.iter().find(|(changed, _)| *changed == field) {
                return *value;
            }
            match field {
                HourField::U10 => Some(30),
                HourField::V10 => Some(-40),
                HourField::Gust => Some(50),
                HourField::Precip => Some(1),
                HourField::Phase => Some(Phase::Snow.code()),
                HourField::Snowline => Some(3000),
                HourField::SnowState => Some(SnowState::Found.code()),
                HourField::TP10 => Some(-60),
                HourField::TP90 => Some(-50),
                HourField::Flags => Some(if mode == Mode::Synthetic { 64 } else { 32 }),
                _ => None,
            }
        })
        .is_some()
    }

    #[test]
    fn each_rule_separates_good_from_bad() {
        use HourField::*;
        let dry = [
            (Phase, Some(0)),
            (Precip, Some(0)),
            (SnowState, Some(5)),
            (Snowline, None),
        ];
        for (changes, expected) in [
            (&[][..], false),
            (&dry, false),
            (&[(Flags, None)], true),
            (&[(Flags, Some(65))], false),
            (&[(Flags, Some(0))], true),
            (&[(Snowline, None)], true),
            (&[(SnowState, Some(2))], true),
            (&[(SnowState, Some(2)), (Snowline, None)], false),
            (&[(SnowState, None), (Snowline, None)], false),
            (&[(SnowState, None)], true),
            (&[(SnowState, Some(5)), (Snowline, None)], true),
            (&[(Phase, Some(0))], true),
            (&dry[..3], true),
            (&[(Precip, Some(0))], true),
            (&[dry[0], dry[2], dry[3], (Precip, Some(1))], true),
            (&[(Precip, None)], false),
            (&[(Phase, None)], false),
            (&[(Gust, Some(49))], false),
            (&[(Gust, Some(48))], true),
            (&[(Gust, None)], false),
            (&[(U10, None)], false),
            (&[(U10, Some(i16::MAX)), (V10, Some(i16::MAX))], true),
            (&[(TP10, Some(-50))], false),
            (&[(TP10, Some(-49))], true),
            (&[(TP10, None)], false),
        ] {
            let result = broken(Mode::Synthetic, true, changes);
            assert_eq!(result, expected, "{changes:?}");
        }
    }

    #[test]
    fn synthetic_flag_belongs_to_the_synthetic_mode_only() {
        for mode in [Mode::Shadow, Mode::Operational] {
            assert!(!broken(mode, true, &[]));
            assert!(broken(mode, true, &[(HourField::Flags, Some(64 + 32))]));
        }
    }

    #[test]
    fn cell_without_a_height_is_empty() {
        let mut empty: Vec<_> = HourField::ALL.iter().map(|&field| (field, None)).collect();
        assert!(!broken(Mode::Synthetic, false, &empty));
        for number in 0..empty.len() {
            empty[number].1 = Some(0);
            assert!(broken(Mode::Synthetic, false, &empty));
            empty[number].1 = None;
        }
    }
}

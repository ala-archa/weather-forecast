//! Whether the observers of Ala-Archa have marked precipitation in six hours.
//!
//! It is a mark in a report from the lower station: no amount of water, no snow at the
//! height of the hut and nothing about the time between the reports.

use super::{Amount, Precipitation, WeatherReport};
use crate::domain::{Gap, Interval, Reading, UtcInstant, UtcSecond};

/// Changes together with the meaning of the mark, the words have their own version.
pub const MARK_VERSION: &str = "ala-archa-mark-1";

const HOUR_S: i64 = 3600;
const BLOCK_S: i64 = 6 * HOUR_S;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// At the time of the report.
    Now,
    /// Within the hour before the report.
    Recent,
    /// Some time in the block, when is not known.
    Past,
}

/// What the reports tell about one block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockMark {
    /// Without its beginning, with its end.
    pub block: Interval,
    /// Reports with precipitation, the same one twice when it tells of it in two ways.
    pub marks: Vec<(UtcSecond, Evidence)>,
    /// Both reports are here and nothing in them is unknown.
    pub is_complete: bool,
    /// The last change of the reports that were used and when it was available.
    pub revision: Option<i64>,
    pub ready_at: Option<UtcInstant>,
}

impl BlockMark {
    /// One mark is enough for a yes, only complete reports without any are a no.
    pub fn outcome(&self) -> Option<bool> {
        match (self.marks.is_empty(), self.is_complete) {
            (false, _) => Some(true),
            (true, true) => Some(false),
            (true, false) => None,
        }
    }
}

/// Marks of every six hours of a window. Nothing when it does not consist of the blocks
/// that end at the main times of the reports, 00, 06, 12 and 18 UTC.
///
/// WIS2 does not tell whether a silent report had nothing to say, so silence is unknown
/// here even where the original report would give a no.
pub fn block_marks(window: Interval, reports: &[WeatherReport]) -> Option<Vec<BlockMark>> {
    let start = window.start().unix();
    if start % BLOCK_S != 0 || window.duration_s() % BLOCK_S != 0 {
        return None;
    }
    (0..window.duration_s() / BLOCK_S)
        .map(|number| {
            let edge = |blocks: i64| window.start().checked_add(blocks * BLOCK_S).ok();
            let block = Interval::new(edge(number)?, edge(number + 1)?).ok()?;
            mark(block, reports)
        })
        .collect()
}

fn mark(block: Interval, reports: &[WeatherReport]) -> Option<BlockMark> {
    let middle = block.start().checked_add(BLOCK_S / 2).ok()?;
    let mut found = BlockMark {
        block,
        marks: Vec::new(),
        is_complete: true,
        revision: None,
        ready_at: None,
    };
    for time in [middle, block.end()] {
        let Some(report) = reports.iter().find(|one| one.observed_at == time.into()) else {
            found.is_complete = false;
            continue;
        };
        found.revision = found.revision.max(Some(report.revision));
        found.ready_at = found.ready_at.max(Some(report.ready_at));
        match report.present.usable().map(|one| one.precipitation) {
            Some(Precipitation::Now) => found.marks.push((time, Evidence::Now)),
            Some(Precipitation::Recent) => found.marks.push((time, Evidence::Recent)),
            Some(Precipitation::None) => {}
            None => found.is_complete = false,
        }
        // The past weather is asked for only where its period is the whole block.
        if time != block.end() {
            continue;
        }
        let past = report.past.map(|one| {
            let past = one.usable().copied();
            past.filter(|past| past.since == block.start().into())
        });
        if past.iter().flatten().any(|past| past.is_wet) {
            found.marks.push((time, Evidence::Past));
        }
        found.is_complete &= past.iter().all(Option::is_some);
    }
    Some(found)
}

/// Water in millimetres that was measured over exactly this time. It does not follow from
/// the marks, neither do they follow from it, and another period is not cut to fit.
pub fn measured_amount(window: Interval, reports: &[WeatherReport]) -> Reading<f64> {
    let (since, until) = (window.start().into(), window.end().into());
    let of_window = reports
        .iter()
        .filter(|one| one.observed_at == until)
        .flat_map(|one| &one.amounts)
        .filter(|(start, _)| *start == Some(since));
    let mut found = of_window.map(|(_, amount)| amount.usable().copied());
    let Some(first) = found.next() else {
        return Reading::Missing(Gap::Absent);
    };
    match first {
        // Another number for the same time is a conflict.
        Some(Amount::Millimetres(value)) if found.all(|other| other == first) => {
            Reading::Valid(value)
        }
        _ => Reading::Missing(Gap::Invalid),
    }
}

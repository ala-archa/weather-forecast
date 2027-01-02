//! The forecast in all cells of the grid. A cell is calculated by the same code as the hut.

use std::array;
use std::collections::BTreeSet;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use thiserror::Error;

use ala::core::{
    Absent, HourAir, HourScenarios, Inflow, PointHour, PointScenarios, Relief, Spot, Voice, chill,
    round_together,
};
use ala::domain::{Flags, Mode, Phase, TimeError};
use ala::geo::{Cell, Grid, LonLat, ProjectionError, SIDE};
use ala::ingest::Models;
use ala::wire::{Hour, HourField, ObjectEntry, PackError, Packed, Static, StaticField, ValueError};

/// Without any of these an hour is not worth publishing.
pub const REQUIRED: [HourField; 4] = [
    HourField::T2,
    HourField::U10,
    HourField::Gust,
    HourField::Precip,
];
/// Stored units of water in one mm.
const WATER_STEPS: f64 = 100.0;

#[derive(Debug, Error)]
pub enum CellsError {
    #[error(transparent)]
    Time(#[from] TimeError),
    #[error(transparent)]
    Place(#[from] ProjectionError),
    #[error(transparent)]
    Value(#[from] ValueError),
    #[error(transparent)]
    Pack(#[from] PackError),
    #[error("cannot keep an object: {0}")]
    Keep(io::Error),
    #[error("cannot start a thread: {0}")]
    Thread(io::Error),
    #[error("a thread of the calculation has failed")]
    Failed,
}

/// The real ground of the grid.
pub struct Ground {
    /// In metres above EGM2008, absent where it is not known.
    pub heights: Vec<Option<f64>>,
    pub planes: Static,
}

impl Ground {
    /// Takes the heights and the percents of ice in the order of the cells.
    pub fn new(heights: impl Iterator<Item = Option<f64>>, ice: &[u8]) -> Result<Self, ValueError> {
        let heights: Vec<_> = heights.collect();
        let mut planes = Static::missing();
        for cell in Grid::cells() {
            let height = heights.get(cell.index()).copied().flatten();
            let ice = ice.get(cell.index()).copied().map(f64::from);
            planes.set(StaticField::Height, cell, height)?;
            planes.set(StaticField::Ice, cell, ice)?;
        }
        Ok(Self { heights, planes })
    }

    pub fn known(&self) -> usize {
        self.heights.iter().flatten().count()
    }
}

/// Centres of all cells in their order.
pub fn centres(grid: Grid) -> Result<Vec<LonLat>, ProjectionError> {
    Grid::cells()
        .map(|cell| LonLat::try_from(grid.center(cell)))
        .collect()
}

/// An hour that has been calculated and kept.
#[derive(Debug)]
pub struct Done {
    pub entry: ObjectEntry,
    /// Cells with a value, in the order of [`REQUIRED`].
    pub known: [usize; REQUIRED.len()],
    pub lost: Lost,
    pub used: Used,
    /// Cells whose wind is only that over the relief.
    pub over_relief: usize,
    /// Those of them where the air goes back in the calculation.
    pub flowing_back: usize,
}

/// Values that the format cannot hold, they are missing in the object.
#[derive(Debug, Default)]
pub struct Lost {
    pub count: usize,
    pub first: Option<ValueError>,
}

/// Positions of the runs that have given something to the shown values.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Used {
    pub runs: BTreeSet<usize>,
    pub ensembles: BTreeSet<usize>,
    /// Those of the runs that have taken the gradient of others.
    borrowers: BTreeSet<usize>,
}

/// The air over the real ground: its heights and, when it is known, the flow around it.
#[derive(Clone, Copy)]
pub struct Surroundings<'a> {
    pub ground: &'a Ground,
    pub relief: Option<&'a Relief>,
}

/// Cells of an area with the place that stands for all of it.
struct Area<'a> {
    spots: Vec<(Cell, Spot)>,
    /// Without a relief nothing needs the centre.
    relief: Option<(&'a Relief, Spot)>,
}

/// Calculates all hours of the inputs. Every thread holds only the hours that share
/// their water, and an hour is given away as soon as it is ready, in any order.
pub fn calculate(
    models: &Models,
    Surroundings { ground, relief }: Surroundings<'_>,
    (grid, mode): (Grid, Mode),
    threads: u32,
    keep: impl Fn(&Packed) -> io::Result<()> + Sync,
) -> Result<Vec<Done>, CellsError> {
    let mut flags = Flags::UNCALIBRATED;
    if mode == Mode::Synthetic {
        flags |= Flags::SYNTHETIC;
    }
    let cells = Grid::cells().zip(centres(grid)?).zip(&ground.heights);
    let cells = cells.filter_map(|((cell, centre), height)| Some((cell, centre, (*height)?)));
    let spots: Vec<_> = cells
        .map(|(cell, centre, height)| (cell, models.inputs.spot(centre, height)))
        .collect();
    let middle = Cell::new(SIDE / 2, SIDE / 2);
    let relief = match relief.zip(middle) {
        // The wind is taken far above any ground, the height of the spot plays no part.
        Some((relief, cell)) => {
            let centre = LonLat::try_from(grid.center(cell))?;
            Some((relief, models.inputs.spot(centre, 0.0)))
        }
        None => None,
    };
    let area = Area { spots, relief };
    let blocks = models.inputs.water_blocks();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        while let Some(block) = blocks.get(next.fetch_add(1, Ordering::Relaxed)) {
            done.extend(calculate_block(models, &area, block, flags, &keep)?);
        }
        Ok::<_, CellsError>(done)
    };
    let mut done = thread::scope(|scope| {
        let start = |_| {
            let started = thread::Builder::new().spawn_scoped(scope, work);
            started.map_err(CellsError::Thread)
        };
        let started: Vec<_> = (0..threads.max(1)).map(start).collect();
        let mut all = Vec::with_capacity(blocks.len());
        for thread in started {
            all.extend(thread?.join().map_err(|_| CellsError::Failed)??);
        }
        Ok::<_, CellsError>(all)
    })?;
    done.sort_by_key(|one| one.entry.id);
    Ok(done)
}

/// An hour in the works.
struct Work<'a> {
    offset: u32,
    air: &'a HourAir<'a>,
    scenarios: HourScenarios<'a>,
    /// Nothing when the wind stays as the models give it.
    inflow: Option<Inflow<'a>>,
    over_relief: usize,
    flowing_back: usize,
    planes: Hour,
    lost: Lost,
    used: Used,
}

fn calculate_block(
    models: &Models,
    area: &Area<'_>,
    block: &Range<u32>,
    flags: Flags,
    keep: impl Fn(&Packed) -> io::Result<()>,
) -> Result<Vec<Done>, CellsError> {
    let air = block.clone().map(|number| models.inputs.hour(number));
    let air = air.collect::<Result<Vec<_>, _>>()?;
    let hours = block.clone().zip(&air).map(|(offset, air)| {
        Ok(Work {
            offset,
            air,
            scenarios: models.ensembles.hour(air)?,
            inflow: (area.relief.as_ref()).and_then(|(relief, centre)| air.inflow(relief, centre)),
            over_relief: 0,
            flowing_back: 0,
            planes: Hour::missing(),
            lost: Lost::default(),
            used: Used::default(),
        })
    });
    let mut hours = hours.collect::<Result<Vec<_>, TimeError>>()?;

    for (cell, spot) in &area.spots {
        let points = hours.iter_mut().map(|hour| {
            let point = hour.air.at(spot);
            if area.relief.is_none() {
                return point;
            }
            let inflow = hour.inflow.as_ref();
            let changed = hour.air.over_relief(point, (spot, *cell), inflow);
            // Even where it is not shown, the usual wind is what the other is compared with.
            hour.used.add_wind(&point);
            if changed.is_whole {
                hour.over_relief += 1;
                hour.flowing_back += usize::from(changed.flows_back);
            }
            changed.hour
        });
        let points = shown_together(points.collect(), spot);
        for (hour, point) in hours.iter_mut().zip(&points) {
            let scenarios = hour.scenarios.at(spot);
            hour.used.add(point, &scenarios);
            show(hour, *cell, point, &scenarios, flags);
        }
    }

    let done = hours.into_iter().map(|mut hour| {
        hour.used.add_lenders(models);
        let packed = Packed::of_hour(hour.offset, &hour.planes)?;
        keep(&packed).map_err(CellsError::Keep)?;
        let known = REQUIRED.map(|field| {
            let cells = Grid::cells();
            let cells = cells.filter(|&cell| hour.planes.get(field, cell).is_some());
            cells.count()
        });
        Ok(Done {
            entry: packed.entry,
            known,
            lost: hour.lost,
            used: hour.used,
            over_relief: hour.over_relief,
            flowing_back: hour.flowing_back,
        })
    });
    done.collect()
}

/// Rounds the water of the hours together, so that their sum stays right. What is dry
/// is decided by the rounded amount.
fn shown_together(mut points: Vec<PointHour>, spot: &Spot) -> Vec<PointHour> {
    let amounts = points.iter().filter_map(|point| point.water.values);
    let amounts: Vec<f64> = amounts.map(|[amount]| amount).collect();
    let rounded = round_together(&amounts, WATER_STEPS).unwrap_or(amounts);
    let wet = points
        .iter_mut()
        .filter(|point| point.water.values.is_some());
    for (point, amount) in wet.zip(rounded) {
        point.water.values = Some([amount]);
        *point = point.showing(amount, spot);
    }
    points
}

fn show(
    hour: &mut Work<'_>,
    cell: Cell,
    point: &PointHour,
    scenarios: &PointScenarios,
    flags: Flags,
) {
    let [u, v] = split(point.wind.values);
    let temperature = point.temperature.values.map(|[value]| value);
    let [low, _, high] = split(scenarios.temperature.value);
    let snowline = point.snowline.crossing;
    let mut set = |field: HourField, value: Option<f64>| {
        if let Err(error) = hour.planes.set(field, cell, value) {
            hour.lost.count += 1;
            hour.lost.first.get_or_insert(error);
        }
        hour.planes.get(field, cell)
    };
    set(HourField::T2, temperature);
    let shown_wind = set(HourField::U10, u).zip(set(HourField::V10, v));
    // All three numbers are rounded, the gust must not become weaker than the wind.
    let gust = point.gust.map(|gust| {
        let shown = shown_wind.map_or(0.0, |(u, v)| u.hypot(v));
        gust.speed.ms().max(shown)
    });
    set(HourField::Gust, gust);
    set(HourField::Rh2, point.humidity);
    set(HourField::Ps, point.pressure.values.map(|[value]| value));
    set(HourField::Precip, point.water.values.map(|[value]| value));
    set(HourField::Phase, Some(point.phase.code().into()));
    set(HourField::Snowline, snowline.height());
    set(HourField::Freezing, point.freezing.crossing.height());
    set(HourField::Cloud, point.cloud.values.map(|[value]| value));
    set(
        HourField::PWet,
        scenarios.wet.value.map(|part| part * 100.0),
    );
    // It is known only in every third hour and out of one ensemble, so it is not shown.
    set(HourField::PGust, None);
    // Of the mean wind, never of a gust.
    let cold = temperature.zip(point.chilling);
    let cold = cold.and_then(|(temperature, wind)| chill(temperature, wind));
    set(HourField::Chill, cold);
    set(HourField::TP10, low);
    set(HourField::TP90, high);
    set(HourField::SnowState, Some(snowline.state().code().into()));
    let flags = flags | remarks(point, scenarios);
    set(HourField::Flags, Some(flags.code().into()));
}

/// Remarks about everything that is shown in the cell.
fn remarks(point: &PointHour, scenarios: &PointScenarios) -> Flags {
    let mut flags = point.temperature.flags
        | point.pressure.flags
        | point.wind.flags
        | point.cloud.flags
        | point.wet_bulb_flags
        | point.water.flags
        | point.gust_flags
        | point.melting.flags()
        | point.freezing.flags()
        | scenarios.temperature.flags
        | scenarios.wet.flags;
    if point.phase == Phase::Unknown {
        flags |= Flags::PHASE_UNCERTAIN;
    }
    flags
}

impl Used {
    fn add(&mut self, point: &PointHour, scenarios: &PointScenarios) {
        fn runs<const N: usize>(
            voices: &[Result<Voice<N>, Absent>],
        ) -> impl Iterator<Item = usize> {
            voices.iter().flatten().map(|voice| voice.run)
        }
        let gusts = point.gust_voices.iter().flatten();
        let lines = [point.melting, point.freezing];
        let scenarios = [scenarios.temperature.voices, scenarios.wet.voices];
        let scenarios = scenarios.as_flattened().iter().flatten();
        let all = runs(&point.temperature.voices)
            .chain(runs(&point.pressure.voices))
            .chain(runs(&point.wind.voices))
            .chain(runs(&point.cloud.voices))
            .chain(runs(&point.air.voices))
            .chain(runs(&point.water.voices))
            .chain(gusts.map(|one| one.voice.run))
            .chain(lines.iter().flat_map(|line| line.runs).flatten())
            .chain(scenarios.clone().filter_map(|voice| voice.base));
        let gradients = point.temperature.voices.iter().flatten();
        let gradients = gradients.map(|voice| (voice.run, voice.flags));
        let air = point.air.voices.iter().flatten();
        for (run, flags) in gradients.chain(air.map(|voice| (voice.run, voice.flags))) {
            if flags.contains(Flags::BORROWED) {
                self.borrowers.insert(run);
            }
        }
        // Nearly every cell has the same ones.
        for run in all {
            self.runs.insert(run);
        }
        for voice in scenarios {
            self.ensembles.insert(voice.run);
        }
    }

    fn add_wind(&mut self, point: &PointHour) {
        let wind = point.wind.voices.iter().flatten().map(|voice| voice.run);
        let gusts = point.gust_voices.iter().flatten();
        for run in wind.chain(gusts.map(|one| one.voice.run)) {
            self.runs.insert(run);
        }
    }

    fn add_lenders(&mut self, models: &Models) {
        for &run in &self.borrowers {
            self.runs.extend(models.inputs.lenders(run));
        }
    }
}

fn split<const N: usize>(values: Option<[f64; N]>) -> [Option<f64>; N] {
    array::from_fn(|number| values.map(|values| values[number]))
}

#[cfg(test)]
mod tests {
    // Clippy exempts only test functions, not the helpers they share.
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex};

    use ala::core::{Ensembles, Inputs, ModelRun, Node, Series, Thresholds, Total};
    use ala::domain::{Family, Interval, SnowState, UtcHour, UtcSecond};
    use ala::geo::{Layout, Mesh, Zone};
    use ala::wire::Object;

    use super::*;

    const HOURS: u32 = 6;

    fn grid() -> Grid {
        Grid::new(Zone::DEFAULT, 459_531, 4_710_825)
    }

    fn time(hour: i64) -> UtcSecond {
        let start: UtcSecond = "2026-12-29T06:00:00Z".parse().unwrap();
        start.checked_add(hour * 3600).unwrap()
    }

    /// Steady air over the whole area with the water of one or of several periods.
    fn node(temperature: f64, [u, v]: [f64; 2], water: &[(i64, i64, f64)]) -> Node {
        let schedule: Arc<[UtcSecond]> = (0..=i64::from(HOURS)).map(time).collect();
        let steady = |value| Series::new(&schedule, |_| value);
        let total = |&(start, end, amount): &(i64, i64, f64)| Total {
            origin: (),
            interval: Interval::new(time(start), time(end)).unwrap(),
            amount,
            error: 0.0,
        };
        Node {
            height: Some(3000.0),
            pressure: steady(Some(700.0)),
            temperature: steady(Some(temperature)),
            vapour: steady(Some(2.0)),
            wind: [steady(Some(u)), steady(Some(v))],
            cloud: steady(Some(50.0)),
            levels: Vec::new(),
            water: water.iter().map(total).collect(),
            maxima: Vec::new(),
            gust: steady(Some(0.0)),
        }
    }

    fn models(node: &Node) -> Models {
        let places = [42.25, 42.5, 42.75].map(|lat| [74.5, 74.75].map(|lon| LonLat { lon, lat }));
        let places = places.as_flattened().to_vec();
        let run = ModelRun {
            family: Family::Icon,
            start: time(-6),
            is_thermometer: false,
            has_levels: false,
            has_own_pressure: true,
            mesh: 0,
            nodes: vec![Some(node.clone()); places.len()],
            water_periods: node.water.iter().map(|total| total.interval).collect(),
        };
        let mesh = Mesh::new(Layout::Regular { step_deg: 0.25 }, places).unwrap();
        let first = UtcHour::try_from(time(0)).unwrap();
        let thresholds = Thresholds {
            wet: 0.1,
            gust: 15.0,
        };
        Models {
            inputs: Inputs::new(first, HOURS, vec![mesh], vec![run]).unwrap(),
            origins: Vec::new(),
            ensembles: Ensembles::new(Vec::new(), thresholds),
            ensemble_origins: Vec::new(),
            refused: Vec::new(),
        }
    }

    /// Only a few cells have a height, the first one has not.
    fn ground() -> Ground {
        let height = |cell: Cell| {
            let index = cell.index();
            (index % 1000 == 1).then_some(3000.0 + (index / 1000) as f64 * 10.0)
        };
        Ground::new(Grid::cells().map(height), &[]).unwrap()
    }

    fn cell() -> Cell {
        Cell::from_index(1).unwrap()
    }

    fn hours(node: &Node, mode: Mode, threads: u32) -> Vec<(Done, Hour)> {
        let objects = Mutex::new(Vec::new());
        let keep = |packed: &Packed| {
            let bytes = packed.bytes.clone();
            objects.lock().unwrap().push((packed.entry.id, bytes));
            Ok(())
        };
        let around = Surroundings {
            ground: &ground(),
            relief: None,
        };
        let done = calculate(&models(node), around, (grid(), mode), threads, keep).unwrap();
        let objects = objects.into_inner().unwrap();
        let hour = |one: Done| {
            let (_, bytes) = objects.iter().find(|(id, _)| *id == one.entry.id).unwrap();
            let Object::Hour(hour) = one.entry.unpack(bytes).unwrap() else {
                unreachable!("{:?}", one.entry)
            };
            (one, hour)
        };
        done.into_iter().map(hour).collect()
    }

    fn shadow(node: &Node) -> Vec<(Done, Hour)> {
        hours(node, Mode::Shadow, 2)
    }

    #[test]
    fn hours_with_common_water_are_rounded_together() {
        // A third of 0.02 mm is 0.0067 and would become 0.01 in each hour.
        let found = shadow(&node(-5.0, [3.0, 4.0], &[(0, 3, 0.02), (3, 6, 0.013)]));
        let all = |field| -> Vec<_> {
            let hours = found.iter();
            hours.map(|(_, hour)| hour.get(field, cell())).collect()
        };
        let water = [0.01, 0.01, 0.0, 0.01, 0.0, 0.0].map(Some);
        assert_eq!(all(HourField::Precip), water);
        // The phase follows what is shown, also where the exact amount says the opposite.
        let snow = [3.0, 3.0, 0.0, 3.0, 0.0, 0.0].map(Some);
        assert_eq!(all(HourField::Phase), snow);
        let states = all(HourField::SnowState);
        let dry = Some(f64::from(SnowState::Dry.code()));
        assert_eq!(
            states.iter().map(|one| *one == dry).collect::<Vec<_>>(),
            [false, false, true, false, true, true]
        );
    }

    #[test]
    fn shown_gust_is_never_below_the_shown_wind() {
        // The wind is 5.0912 m/s, but its components are shown as 3.7 and 3.7.
        let found = shadow(&node(-5.0, [3.65, 3.65], &[]));
        let hour = &found[0].1;
        assert_eq!(hour.get(HourField::U10, cell()), Some(3.7));
        // By itself it would be 5.2, and that is less than 5.2326.
        let gust = hour.get(HourField::Gust, cell()).unwrap();
        assert!(gust + 0.05 >= 3.7_f64.hypot(3.7), "{gust}");
        let worst = shadow(&node(-5.0, [3.752, 9.152], &[]));
        let hour = &worst[0].1;
        let [u, v, gust] = [HourField::U10, HourField::V10, HourField::Gust]
            .map(|field| hour.get(field, cell()).unwrap());
        assert!(gust + 0.05 >= u.hypot(v), "{gust} {u} {v}");
    }

    #[test]
    fn flags_tell_the_mode_and_the_doubts() {
        let wet = node(-5.0, [3.0, 4.0], &[(0, 6, 6.0)]);
        let flags = |node: &Node, mode| {
            let hour = &hours(node, mode, 2)[0].1;
            Flags::try_from(hour.get(HourField::Flags, cell()).unwrap() as i16).unwrap()
        };
        for mode in [Mode::Synthetic, Mode::Shadow, Mode::Operational] {
            let found = flags(&wet, mode);
            assert_eq!(found.contains(Flags::SYNTHETIC), mode == Mode::Synthetic);
            assert!(found.contains(Flags::UNCALIBRATED | Flags::DISAGGREGATED));
            assert!(found.contains(Flags::MISSING_INPUT | Flags::DEGRADED));
            assert!(!found.contains(Flags::FALLBACK_DEM));
            assert!(!found.contains(Flags::PHASE_UNCERTAIN));
        }
        // It rains or snows, but without the humidity nobody knows which.
        let schedule: Arc<[UtcSecond]> = (0..=6).map(time).collect();
        let doubtful = Node {
            vapour: Series::new(&schedule, |_| None),
            ..wet
        };
        assert!(flags(&doubtful, Mode::Shadow).contains(Flags::PHASE_UNCERTAIN));
    }

    #[test]
    fn cell_without_a_height_is_empty_and_not_counted() {
        let found = shadow(&node(-5.0, [3.0, 4.0], &[(0, 6, 6.0)]));
        let known = ground().known();
        assert_eq!((found.len(), known), (6, 56));
        let empty = Cell::from_index(0).unwrap();
        for (done, hour) in &found {
            assert_eq!(done.known, [known; REQUIRED.len()]);
            assert_eq!(hour.get(HourField::Flags, empty), None);
            assert_eq!(hour.get(HourField::T2, empty), None);
            // Neither a guess nor zero: no ensemble has it for every hour.
            assert_eq!(hour.get(HourField::PGust, cell()), None);
        }
    }

    #[test]
    fn number_of_threads_changes_nothing() {
        let node = node(1.0, [3.0, 4.0], &[(0, 3, 0.02), (3, 6, 0.013)]);
        let entries = |threads| {
            let found = hours(&node, Mode::Shadow, threads).into_iter();
            found.map(|(done, _)| done.entry).collect::<Vec<_>>()
        };
        let one = entries(1);
        assert_eq!(one, entries(5));
        let ids: Vec<_> = one.iter().map(|entry| entry.id.to_string()).collect();
        assert_eq!(ids, ["h000", "h001", "h002", "h003", "h004", "h005"]);
    }

    #[test]
    fn value_that_does_not_fit_is_missing_and_reported() {
        let found = shadow(&node(-5.0, [3.0, 4.0], &[(0, 1, 400.0)]));
        let (done, hour) = &found[0];
        assert_eq!(hour.get(HourField::Precip, cell()), None);
        assert_eq!(done.lost.count, 56);
        assert_eq!(done.lost.first.map(|one| one.field), Some("precip"));
        assert_eq!(done.known[3], 0);
    }
}

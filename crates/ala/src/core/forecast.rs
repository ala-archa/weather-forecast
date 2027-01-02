//! The forecast `baseline-1` of one place out of the runs of all models.

use std::ops::Range;

use super::blend::{Absent, Blend, Mean, Voice, completeness};
use super::column::{self, Column, Estimate, Missing, Surface, TEMPERATURE_M, WIND_M, between};
use super::humidity::{Humidity, relative_humidity, wet_bulb};
use super::interval::{Total, amount_over, gust_of_hour, share, stitch};
use super::moment::Series;
use super::relief::{CellWind, Flow, Relief};
use super::snow::{Crossing, is_half, phase};
use super::wind::{Gust, GustKind, published_gust};
use crate::domain::{
    Family, Flags, Interval, Phase, Pressure, PressureUnit, SnowState, SpeedUnit, TimeError,
    UtcHour, UtcSecond, WindSpeed, WindVector,
};
use crate::geo::{Cell, Fit, LonLat, Mesh, Stencil};

const FAMILIES: usize = Family::ALL.len();
pub(super) const HOUR_S: i64 = 3600;
/// Periods of the sources may begin before the forecast and end after it.
const MARGIN_H: usize = 3;
/// Longest period in hours whose water is spread over the hours.
const MAX_PERIOD_H: usize = 6;
/// GFS and IFS, ICON has no levels here.
const PROFILE_FAMILIES: f64 = 2.0;
pub(super) const STENCIL_NODES: usize = 4;

/// Air of every run above every node at one moment.
type AllAir = Vec<Vec<Option<Air>>>;

/// One level of pressure above a node.
#[derive(Debug, Clone)]
pub struct LevelSeries {
    pub pressure: Pressure,
    pub height: Series,
    pub temperature: Series,
    pub vapour: Series,
    /// Towards the east and towards the north.
    pub wind: [Series; 2],
}

/// Everything that a run gives at one node, in the units of this module: °C, hPa, m/s,
/// mm and percent.
#[derive(Debug, Clone)]
pub struct Node {
    /// Of the ground of the model.
    pub height: Option<f64>,
    pub pressure: Series,
    pub temperature: Series,
    pub vapour: Series,
    pub wind: [Series; 2],
    pub cloud: Series,
    /// From the bottom up.
    pub levels: Vec<LevelSeries>,
    pub water: Vec<Total<()>>,
    /// Strongest gusts of the periods.
    pub maxima: Vec<(Interval, WindSpeed)>,
    /// Gusts of the moments.
    pub gust: Series,
}

/// One run of one model.
#[derive(Debug, Clone)]
pub struct ModelRun {
    pub family: Family,
    pub start: UtcSecond,
    /// It gives the family nothing but its temperature, there it goes before all other runs.
    pub is_thermometer: bool,
    /// Whether the model gives levels of pressure at all.
    pub has_levels: bool,
    /// Whether its pressure is one of the model. One that the provider has derived from the
    /// sea level serves only the humidity of this run.
    pub has_own_pressure: bool,
    /// Position of its nodes among the meshes.
    pub mesh: usize,
    /// In the order of the mesh. Only those that were loaded are present.
    pub nodes: Vec<Option<Node>>,
    /// Shortest periods that the source gives water for.
    pub water_periods: Vec<Interval>,
}

/// Immutable inputs of the forecast.
#[derive(Debug)]
pub struct Inputs {
    first: UtcHour,
    meshes: Vec<Mesh>,
    runs: Vec<ModelRun>,
    /// Runs of every family from the best to the last resort, without its thermometers.
    families: [Vec<usize>; FAMILIES],
    /// Runs of every family that give only the temperature, in the same order.
    thermometers: [Vec<usize>; FAMILIES],
    /// Where the loaded nodes of every run lie among the nodes of the others.
    spots: Vec<Vec<Option<Spot>>>,
    water: [Served; FAMILIES],
    gusts: [Served; FAMILIES],
}

/// A place on the real ground.
#[derive(Debug, Clone)]
pub struct Spot {
    ground: f64,
    /// For every mesh.
    stencils: Vec<Option<Stencil>>,
}

impl Spot {
    pub fn new(meshes: &[Mesh], place: LonLat, ground: f64) -> Self {
        let stencils = meshes.iter().map(|mesh| mesh.stencil(place)).collect();
        Self { ground, stencils }
    }

    pub fn stencil(&self, mesh: usize) -> Option<Stencil> {
        self.stencils.get(mesh).copied().flatten()
    }
}

/// Values of one run over one period, for every node of its mesh.
#[derive(Debug)]
struct Window {
    run: usize,
    period: Interval,
    values: Vec<Option<f64>>,
    /// The value belongs to the start of the period only.
    is_moment: bool,
}

/// Periods of one family and which of them serves an hour.
#[derive(Debug)]
struct Served {
    windows: Vec<Window>,
    /// From `MARGIN_H` before the first hour of the forecast.
    hours: Vec<Option<usize>>,
}

impl Served {
    /// Takes the windows from the best to the last resort. Those with gaps go after all others.
    fn new(first: UtcSecond, hours: usize, runs: &[ModelRun], mut windows: Vec<Window>) -> Self {
        windows.sort_by_key(|window| {
            let nodes = runs[window.run].nodes.iter().zip(&window.values);
            nodes
                .filter(|(node, _)| node.is_some())
                .any(|(_, value)| value.is_none())
        });
        let periods: Vec<_> = windows.iter().map(|window| window.period).collect();
        let wanted = MARGIN_H..hours - MARGIN_H;
        let hours = stitch(first, hours, &wanted, &periods);
        Self { windows, hours }
    }

    fn at(&self, hour: usize) -> Option<&Window> {
        self.windows.get(self.hours.get(hour).copied().flatten()?)
    }
}

impl Inputs {
    /// The better runs go first: of a finer grid, then the later ones.
    pub fn new(
        first: UtcHour,
        hours: u32,
        meshes: Vec<Mesh>,
        runs: Vec<ModelRun>,
    ) -> Result<Self, TimeError> {
        let [families, thermometers] = [false, true].map(|is_thermometer| {
            Family::ALL.map(|family| {
                let own = runs.iter().enumerate();
                let own = own.filter(|(_, run)| {
                    run.family == family && run.is_thermometer == is_thermometer
                });
                own.map(|(number, _)| number).collect::<Vec<_>>()
            })
        });
        let spots = runs.iter().map(|run| {
            let places = meshes.get(run.mesh).map(Mesh::nodes).unwrap_or_default();
            let nodes = run.nodes.iter().zip(places);
            let spot = |(node, place): (&Option<Node>, &LonLat)| {
                let height = node.as_ref()?.height?;
                Some(Spot::new(&meshes, *place, height))
            };
            nodes.map(spot).collect()
        });
        let spots = spots.collect();

        let start = first.start().checked_add(-(MARGIN_H as i64) * HOUR_S)?;
        let count = hours as usize + 2 * MARGIN_H;
        let starts = (0..count).map(|hour| start.checked_add(hour as i64 * HOUR_S));
        let all = starts
            .map(|start| Interval::hour(UtcHour::try_from(start?)?))
            .collect::<Result<Vec<_>, _>>()?;
        let served = |of_run: &dyn Fn(usize, &ModelRun) -> Vec<Window>| {
            families.each_ref().map(|own| {
                let windows = own.iter().flat_map(|&number| of_run(number, &runs[number]));
                Served::new(start, count, &runs, windows.collect())
            })
        };
        let water = served(&water_windows);
        let gusts = served(&|number, run| gust_windows(number, run, &all));
        Ok(Self {
            first,
            meshes,
            runs,
            families,
            thermometers,
            spots,
            water,
            gusts,
        })
    }

    pub fn spot(&self, place: LonLat, ground: f64) -> Spot {
        Spot::new(&self.meshes, place, ground)
    }

    pub fn runs(&self) -> &[ModelRun] {
        &self.runs
    }

    /// Hours of the forecast that share the water of a longer period of some source. Their
    /// amounts have to be rounded together, any other hour stands alone.
    pub fn water_blocks(&self) -> Vec<Range<u32>> {
        let hours = self.water.iter().map(|served| served.hours.len()).max();
        let last = hours.unwrap_or_default().saturating_sub(MARGIN_H);
        let mut blocks: Vec<Range<u32>> = Vec::new();
        for (number, hour) in (0_u32..).zip(MARGIN_H..last) {
            let is_joined = self.water.iter().any(|served| {
                let [before, own] = [hour - 1, hour].map(|hour| served.at(hour));
                before
                    .zip(own)
                    .is_some_and(|(one, other)| std::ptr::eq(one, other))
            });
            match blocks.last_mut() {
                Some(block) if is_joined => block.end = number + 1,
                _ => blocks.push(number..number + 1),
            }
        }
        blocks
    }

    /// Runs that may have given their gradient to a run that has none, see [`Flags::BORROWED`].
    pub fn lenders(&self, run: usize) -> Vec<usize> {
        let Some(own) = self.runs.get(run) else {
            return Vec::new();
        };
        let first = |family| self.with_levels(family, own.start).next();
        if !own.has_levels
            && let Some(lender) = first(own.family)
        {
            return vec![lender];
        }
        Family::ALL.into_iter().filter_map(first).collect()
    }

    /// Runs of a family with levels, those with the given start go first.
    fn with_levels(&self, family: Family, start: UtcSecond) -> impl Iterator<Item = usize> {
        let runs = &self.runs;
        let own = self.families[family as usize].iter().copied();
        let own = own.filter(|&run| runs[run].has_levels);
        let same = own.clone().filter(move |&run| runs[run].start == start);
        let others = own.filter(move |&run| runs[run].start != start);
        same.chain(others)
    }

    /// Prepares an hour for any number of places, `number` counts from the first one.
    pub fn hour(&self, number: u32) -> Result<HourAir<'_>, TimeError> {
        let start = self.first.checked_add(number.into())?;
        let time = |seconds| start.start().checked_add(seconds);
        let (middle, end) = (time(HOUR_S / 2)?, time(HOUR_S)?);
        Ok(HourAir {
            inputs: self,
            start,
            number: number as usize + MARGIN_H,
            at_start: self.air(start.start(), |_| true),
            at_middle: self.air(middle, |run| run.has_levels),
            at_end: self.air(end, |_| true),
        })
    }

    fn air(&self, time: UtcSecond, is_needed: impl Fn(&ModelRun) -> bool) -> AllAir {
        let of_run = |run: &ModelRun| {
            let nodes = run.nodes.iter().filter(|_| is_needed(run));
            nodes
                .map(|node| Air::of(node.as_ref()?, time))
                .collect::<Vec<_>>()
        };
        self.runs.iter().map(of_run).collect()
    }
}

fn water_windows(number: usize, run: &ModelRun) -> Vec<Window> {
    let window = |&period: &Interval| {
        let amount = |node: &Option<Node>| {
            let part = amount_over(&(), period, &node.as_ref()?.water).ok()?;
            Some(part.amount)
        };
        window(
            number,
            period,
            false,
            run.nodes.iter().map(amount).collect(),
        )
    };
    run.water_periods.iter().filter_map(window).collect()
}

fn gust_windows(number: usize, run: &ModelRun, hours: &[Interval]) -> Vec<Window> {
    let mut periods: Vec<Interval> = Vec::new();
    for (period, _) in run.nodes.iter().flatten().flat_map(|node| &node.maxima) {
        if !periods.contains(period) {
            periods.push(*period);
        }
    }
    let of_period = |&period: &Interval| {
        let gust = |node: &Option<Node>| {
            let maxima = &node.as_ref()?.maxima;
            let own = maxima.iter().find(|(other, _)| *other == period);
            own.map(|(_, speed)| speed.ms())
        };
        window(number, period, false, run.nodes.iter().map(gust).collect())
    };
    let of_moment = |&hour: &Interval| {
        let gust = |node: &Option<Node>| node.as_ref()?.gust.at(hour.start());
        window(number, hour, true, run.nodes.iter().map(gust).collect())
    };
    let maxima = periods.iter().filter_map(of_period);
    maxima.chain(hours.iter().filter_map(of_moment)).collect()
}

fn window(
    run: usize,
    period: Interval,
    is_moment: bool,
    values: Vec<Option<f64>>,
) -> Option<Window> {
    values.iter().any(Option::is_some).then_some(Window {
        run,
        period,
        values,
        is_moment,
    })
}

/// State of the model above one node at one moment.
#[derive(Debug)]
struct Air {
    column: Column,
    /// Near the ground of the model.
    wind: Option<WindSpeed>,
    cloud: Option<f64>,
}

impl Air {
    fn of(node: &Node, time: UtcSecond) -> Option<Self> {
        let vector = |wind: &[Series; 2]| {
            let [u, v] = wind.each_ref().map(|one| one.at(time));
            WindVector::new(u?, v?).ok()
        };
        let surface = Surface {
            height: node.height?,
            pressure: node.pressure.at(time).and_then(hpa),
            temperature: node.temperature.at(time),
            humidity: node.vapour.at(time).map(Humidity::Vapour),
            wind: vector(&node.wind),
        };
        let level = |level: &LevelSeries| {
            Some(column::Level {
                height: level.height.at(time)?,
                pressure: level.pressure,
                temperature: level.temperature.at(time),
                humidity: level.vapour.at(time).map(Humidity::Vapour),
                wind: vector(&level.wind),
            })
        };
        let levels: Vec<_> = node.levels.iter().filter_map(level).collect();
        // Levels in a wrong order are of no use, but the values near the ground still are.
        let column = Column::new(&surface, &levels).or_else(|_| Column::new(&surface, &[]));
        Some(Self {
            column: column.ok()?,
            wind: surface.wind.map(WindVector::speed),
            cloud: node.cloud.at(time),
        })
    }
}

fn hpa(value: f64) -> Option<Pressure> {
    Pressure::new(value, PressureUnit::HPa).ok()
}

fn speed(ms: f64) -> Option<WindSpeed> {
    WindSpeed::new(ms, SpeedUnit::MetersPerSecond).ok()
}

/// Air of all models during one hour.
#[derive(Debug)]
pub struct HourAir<'a> {
    inputs: &'a Inputs,
    start: UtcHour,
    /// Counted from the margin.
    number: usize,
    at_start: AllAir,
    /// Only of the runs with levels.
    at_middle: AllAir,
    at_end: AllAir,
}

/// Gust of one family brought to the place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GustVoice {
    pub voice: Voice<1>,
    pub kind: GustKind,
}

/// Height of a transition with the runs that it comes from, in the order of [`Family::ALL`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub crossing: Crossing,
    pub runs: [Option<usize>; FAMILIES],
}

impl Line {
    /// Remarks about the number of families with a profile.
    pub fn flags(&self) -> Flags {
        match self.runs.iter().flatten().count() {
            0 => Flags::MISSING_INPUT,
            1 => Flags::MISSING_INPUT | Flags::DEGRADED,
            _ => Flags::NONE,
        }
    }
}

/// The forecast for one place and one hour. Every value stands or is missing by itself.
///
/// Momentary values belong to the start of the hour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointHour {
    pub start: UtcHour,
    /// In °C at 2 m.
    pub temperature: Blend<1>,
    /// In hPa at the ground.
    pub pressure: Blend<1>,
    /// In m/s at 10 m, towards the east and towards the north.
    pub wind: Blend<2>,
    /// Mean wind that the chill is made of. Over the relief it may be stronger than `wind`.
    pub chilling: Option<WindSpeed>,
    /// In percent.
    pub cloud: Blend<1>,
    /// Temperature in °C, vapour and pressure in hPa of the same nodes and families, only
    /// for the humidity.
    pub air: Blend<3>,
    /// In percent over liquid water.
    pub humidity: Option<f64>,
    /// In °C at the start and at the end of the hour.
    pub wet_bulb: [Option<f64>; 2],
    pub wet_bulb_flags: Flags,
    /// In mm during the hour.
    pub water: Blend<1>,
    pub gust: Option<Gust>,
    pub gust_flags: Flags,
    pub gust_voices: [Result<GustVoice, Absent>; FAMILIES],
    /// Where falling snow would melt in the middle of the hour.
    pub melting: Line,
    /// Of snow that melts in the middle of the hour. Dry when nothing falls.
    pub snowline: Line,
    pub freezing: Line,
    pub phase: Phase,
}

impl PointHour {
    /// The same hour with the amount of water that is shown, whether it is dry has to agree.
    pub fn showing(self, water: f64, spot: &Spot) -> Self {
        let (snowline, phase) = falling(Some(water), self.wet_bulb, spot, self.melting);
        Self {
            snowline,
            phase,
            ..self
        }
    }
}

/// The snow line and the phase of an hour with this much water.
fn falling(
    water: Option<f64>,
    wet_bulb: [Option<f64>; 2],
    spot: &Spot,
    melting: Line,
) -> (Line, Phase) {
    let snowline = Line {
        crossing: melting.crossing.during(water),
        ..melting
    };
    let phase = phase(water, wet_bulb, spot.ground, melting.crossing);
    (snowline, phase)
}

/// Wind of the models high above the area during one hour, the same for all its cells.
#[derive(Debug, Clone, Copy)]
pub struct Inflow<'a> {
    relief: &'a Relief,
    /// Weight of the wind over the relief, above 0 and at most 1.
    share: f64,
    /// A family without levels of pressure has none.
    flows: [Result<(Voice<2>, Flow), Absent>; FAMILIES],
}

/// An hour of a cell after the relief of the area has been looked at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverRelief {
    pub hour: PointHour,
    /// Whether the shown wind is that of the relief alone.
    pub is_whole: bool,
    /// Whether the air goes back there in the calculation, as behind a ridge.
    pub flows_back: bool,
}

impl Inflow<'_> {
    /// Whether nothing is left of the wind that does not know the relief.
    pub fn is_full(&self) -> bool {
        self.share >= 1.0
    }

    /// Winds of the families in a cell. All or none, otherwise neighbours would be made of
    /// different models.
    fn winds(&self, cell: Cell) -> Option<[Result<(Voice<2>, CellWind), Absent>; FAMILIES]> {
        let mut winds = [Err(Absent::NoRun); FAMILIES];
        for (wind, flow) in winds.iter_mut().zip(&self.flows) {
            *wind = match flow {
                Ok((voice, flow)) => Ok((*voice, self.relief.wind(flow, cell)?)),
                Err(reason) => Err(*reason),
            };
        }
        Some(winds)
    }
}

type Base<const N: usize> = Result<Voice<N>, Absent>;

/// Values of one family that come from the state of the air.
struct Local {
    temperature: Result<Voice<1>, Absent>,
    pressure: Result<Voice<1>, Absent>,
    wind: Result<Voice<2>, Absent>,
    cloud: Result<Voice<1>, Absent>,
    air: Result<Voice<3>, Absent>,
}

impl HourAir<'_> {
    /// Allocates nothing, it is called for every cell of the map.
    pub fn at(&self, spot: &Spot) -> PointHour {
        let local = Family::ALL.map(|family| self.local(spot, family, &self.at_start));
        let later = Family::ALL.map(|family| self.local(spot, family, &self.at_end).air);
        let temperature = Blend::new(Family::ALL.map(|family| {
            let usual = local[family as usize].temperature;
            self.thermometer(spot, family).unwrap_or(usual)
        }));
        let wind = Blend::new(local.each_ref().map(|one| one.wind));
        let air = Blend::new(local.each_ref().map(|one| one.air));
        let later = Blend::new(later);
        let wet_bulb = [air, later].map(|air| {
            let [temperature, _, pressure] = air.values?;
            wet_bulb(temperature, humidity(&air)?, hpa(pressure)?)
        });
        let water = Blend::new([0, 1, 2].map(|family| self.water(spot, family)));
        let amount = water.values.map(|[amount]| amount);

        let gust_voices = [0, 1, 2].map(|family| self.gust(spot, family, None));
        let (gust, gust_flags) = joined_gust(speed_of(wind.values), &gust_voices);

        let melting = self.line(spot, &self.at_middle, Column::snowline);
        let (snowline, phase) = falling(amount, wet_bulb, spot, melting);
        PointHour {
            start: self.start,
            temperature,
            pressure: Blend::new(local.each_ref().map(|one| one.pressure)),
            wind,
            chilling: speed_of(wind.values),
            cloud: Blend::new(local.each_ref().map(|one| one.cloud)),
            air,
            humidity: humidity(&air),
            wet_bulb,
            wet_bulb_flags: air.flags | later.flags,
            water,
            gust,
            gust_flags,
            gust_voices,
            melting,
            snowline,
            freezing: self.line(spot, &self.at_start, Column::freezing),
            phase,
        }
    }

    /// The wind that the relief of the whole area meets, taken above its `centre`. Nothing
    /// when it is too weak or not known.
    pub fn inflow<'a>(&self, relief: &'a Relief, centre: &Spot) -> Option<Inflow<'a>> {
        let free = Family::ALL.map(|family| self.free_wind(centre, family, relief.height_m()));
        let (mut sum, mut count) = (0.0, 0.0);
        for voice in free.iter().flatten() {
            let [u, v] = voice.values;
            sum += u.hypot(v);
            count += 1.0;
        }
        let share = relief.share(if count > 0.0 { sum / count } else { 0.0 });
        if share <= 0.0 {
            return None;
        }
        let mut flows = [Err(Absent::NoRun); FAMILIES];
        for (flow, voice) in flows.iter_mut().zip(free) {
            *flow = match voice {
                Ok(voice) => Ok((voice, relief.flow(voice.values))),
                Err(reason) => Err(reason),
            };
        }
        Some(Inflow {
            relief,
            share,
            flows,
        })
    }

    /// From the best run of the family that knows it.
    fn free_wind(&self, spot: &Spot, family: Family, height: f64) -> Result<Voice<2>, Absent> {
        let mut found = Err(Absent::NoRun);
        for &run in &self.inputs.families[family as usize] {
            let next = self.mean(spot, run, |node| {
                let air = self.at_start[run].get(node).and_then(Option::as_ref);
                let wind = air.ok_or(Missing::NotGiven)?.column.free_wind(height)?;
                Ok(wind.map(|wind| [wind.u(), wind.v()]))
            });
            prefer(&mut found, next);
            if found.is_ok() {
                break;
            }
        }
        found
    }

    /// The same hour with the wind and the gust that the relief makes of the inflow. Where
    /// it is not known, they stay and are marked. Weak inflows are between the two, then the
    /// voices are only those of the relief.
    ///
    /// The calmness behind the ridges has not been measured. So the gust and the chill are
    /// never milder than those of the wind without the relief, and the places where the air
    /// goes back are marked.
    ///
    /// The height of the cell is already in the calculation of the flow and is not used.
    pub fn over_relief(
        &self,
        mut hour: PointHour,
        (spot, cell): (&Spot, Cell),
        inflow: Option<&Inflow<'_>>,
    ) -> OverRelief {
        let found = inflow.and_then(|inflow| Some((inflow.share, inflow.winds(cell)?)));
        let Some((share, winds)) = found else {
            hour.wind.flags |= Flags::WITHOUT_RELIEF;
            return OverRelief {
                hour,
                is_whole: false,
                flows_back: false,
            };
        };
        let (mut speeds, mut whirls, mut count) = (0.0, 0.0, 0.0);
        let mut flows_back = false;
        for (_, local) in winds.iter().flatten() {
            flows_back |= local.flows_back;
            let [u, v] = local.wind;
            speeds += u.hypot(v);
            whirls += local.gust;
            count += 1.0;
        }
        let (mean, whirls) = (speeds / count, whirls / count);
        let mut wind = Blend::new(winds.map(|one| {
            one.map(|(voice, local)| Voice {
                values: local.wind,
                ..voice
            })
        }));

        // A family without a wind of its own still knows what its gust adds to the wind.
        let mut gust_voices = [0, 1, 2].map(|family: usize| {
            let own = winds[family].map_or(mean, |(_, local)| local.wind[0].hypot(local.wind[1]));
            self.gust(spot, family, speed(own))
        });
        let (mut gust, mut gust_flags) = joined_gust(speed_of(wind.values), &gust_voices);
        // Behind a ridge the mean wind is weak and the gusts are not.
        if let (Some(gust), Some(least)) = (&mut gust, speed(whirls))
            && least > gust.speed
        {
            *gust = Gust {
                speed: least,
                kind: GustKind::Proxy,
            };
            gust_flags |= Flags::PROXY;
        }

        if share < 1.0 {
            wind.values = mixed(hour.wind.values, wind.values, share);
            wind.flags |= hour.wind.flags | Flags::WITHOUT_RELIEF;
            gust = mixed_gust(speed_of(wind.values), hour.gust, gust, share);
            gust_flags |= hour.gust_flags;
        }
        if flows_back {
            wind.flags |= Flags::WITHOUT_RELIEF;
        }
        let speed_of_gust = |gust: Option<Gust>| gust.map(|gust| gust.speed);
        if speed_of_gust(hour.gust) >= speed_of_gust(gust) {
            (gust, gust_flags, gust_voices) = (hour.gust, hour.gust_flags, hour.gust_voices);
        }
        let chilling = stronger(hour.chilling, speed_of(wind.values));
        OverRelief {
            hour: PointHour {
                wind,
                chilling,
                gust,
                gust_flags,
                gust_voices,
                ..hour
            },
            is_whole: share >= 1.0,
            flows_back,
        }
    }

    /// Temperature at the start of the hour from the latest thermometer of the family that
    /// knows it. Without one the family has to speak for itself.
    fn thermometer(&self, spot: &Spot, family: Family) -> Option<Base<1>> {
        let runs = self.inputs.thermometers[family as usize].iter();
        let mut voices = runs.map(|&run| self.local_of(spot, run, &self.at_start).temperature);
        voices.find(Result::is_ok)
    }

    /// Every value is taken from the best run that has it.
    fn local(&self, spot: &Spot, family: Family, air: &AllAir) -> Local {
        let mut found = Local {
            temperature: Err(Absent::NoRun),
            pressure: Err(Absent::NoRun),
            wind: Err(Absent::NoRun),
            cloud: Err(Absent::NoRun),
            air: Err(Absent::NoRun),
        };
        for &run in &self.inputs.families[family as usize] {
            let next = self.local_of(spot, run, air);
            prefer(&mut found.temperature, next.temperature);
            prefer(&mut found.pressure, next.pressure);
            prefer(&mut found.wind, next.wind);
            prefer(&mut found.cloud, next.cloud);
            prefer(&mut found.air, next.air);
            if found.temperature.is_ok()
                && found.pressure.is_ok()
                && found.wind.is_ok()
                && found.cloud.is_ok()
                && found.air.is_ok()
            {
                break;
            }
        }
        found
    }

    fn local_of(&self, spot: &Spot, run: usize, all: &AllAir) -> Local {
        let Some(stencil) = spot.stencil(self.inputs.runs[run].mesh) else {
            let far = Absent::FarNodes;
            return Local {
                temperature: Err(far),
                pressure: Err(far),
                wind: Err(far),
                cloud: Err(far),
                air: Err(far),
            };
        };
        let flags = remark(stencil);
        let (mut temperature, mut pressure) = (Mean::new(flags), Mean::new(flags));
        let (mut wind, mut cloud) = (Mean::new(flags), Mean::new(flags));
        let mut whole = Mean::new(flags);
        for (slot, (node, weight)) in stencil.nodes().enumerate() {
            // Without the height of its ground a node is of no use.
            let Some(air) = all[run].get(node).and_then(Option::as_ref) else {
                continue;
            };
            let height = spot.ground + TEMPERATURE_M;
            let borrowed = match air.column.gradient(height) {
                Some(_) => None,
                None => self.borrowed(all, (run, node), height),
            };
            let local = air.column.local(spot.ground, borrowed);
            let t = local.temperature.map(|one| one.map(|t| [t]));
            let p = local.pressure.map(|one| one.map(|p| [p.hpa()]));
            let e = local.vapour.map(|one| one.map(|e| [e.hpa]));
            let together = || {
                let (t, e, p) = (t?, e?, p?);
                Ok(Estimate {
                    value: [t.value[0], e.value[0], p.value[0]],
                    flags: t.flags | e.flags | p.flags,
                })
            };
            whole.add(slot, weight, together().map_err(Absent::Value));
            temperature.add(slot, weight, t.map_err(Absent::Value));
            pressure.add(slot, weight, p.map_err(Absent::Value));
            let vector = local.wind.map(|one| one.map(|wind| [wind.u(), wind.v()]));
            wind.add(slot, weight, vector.map_err(Absent::Value));
            let percent = air.cloud.ok_or(Absent::Value(Missing::NotGiven));
            cloud.add(slot, weight, percent.map(|percent| plain([percent])));
        }
        Local {
            temperature: temperature.voice(run),
            pressure: if self.inputs.runs[run].has_own_pressure {
                pressure.voice(run)
            } else {
                Err(Absent::Value(Missing::NotGiven))
            },
            wind: wind.voice(run),
            cloud: cloud.voice(run),
            air: whole.voice(run),
        }
    }

    /// Gradient of other columns near a node that has none itself.
    ///
    /// The finer grid of a family takes that of the coarser one. Only without it, as for
    /// the other families, it is the median of all.
    fn borrowed(&self, air: &AllAir, (run, node): (usize, usize), height: f64) -> Option<f64> {
        let spot = self.inputs.spots.get(run)?.get(node)?.as_ref()?;
        let own = &self.inputs.runs[run];
        if !own.has_levels
            && let Some(gradient) = self.gradient(air, spot, (own.family, own.start), height)
        {
            return Some(gradient);
        }
        let of_family = |family| self.gradient(air, spot, (family, own.start), height);
        let mut all = Family::ALL.map(of_family);
        all.sort_by(|one, other| {
            let key = |gradient: &Option<f64>| gradient.unwrap_or(f64::INFINITY);
            key(one).total_cmp(&key(other))
        });
        match all {
            [Some(_), Some(middle), Some(_)] => Some(middle),
            [Some(low), Some(high), None] => Some(f64::midpoint(low, high)),
            [one, ..] => one,
        }
    }

    /// Of the run with the given start if it has one, otherwise of the best that does.
    fn gradient(
        &self,
        air: &AllAir,
        spot: &Spot,
        (family, start): (Family, UtcSecond),
        height: f64,
    ) -> Option<f64> {
        let runs = &self.inputs.runs;
        self.inputs.with_levels(family, start).find_map(|run| {
            let mut mean = Mean::new(Flags::NONE);
            for (slot, (node, weight)) in spot.stencil(runs[run].mesh)?.nodes().enumerate() {
                let air = air[run].get(node).and_then(Option::as_ref);
                let gradient = air.and_then(|air| air.column.gradient(height));
                let gradient = gradient.ok_or(Absent::Value(Missing::NotGiven));
                mean.add(slot, weight, gradient.map(|gradient| plain([gradient])));
            }
            mean.voice(run).ok().map(|voice| voice.values[0])
        })
    }

    fn water(&self, spot: &Spot, family: usize) -> Result<Voice<1>, Absent> {
        let served = &self.inputs.water[family];
        let window = served.at(self.number).ok_or(self.no_period(family))?;
        let mut voice = self.window(spot, window)?;
        if window.period.duration_s() != HOUR_S {
            let share = self.share(spot, window.period).ok_or(Absent::NoPeriod)?;
            voice.values[0] *= share;
            voice.flags |= Flags::DISAGGREGATED;
        }
        Ok(voice)
    }

    /// Part of the water of a longer period that falls in this hour, as the models with
    /// sums of every hour tell.
    pub(super) fn share(&self, spot: &Spot, period: Interval) -> Option<f64> {
        let hours = usize::try_from(period.duration_s() / HOUR_S).ok()?;
        if hours > MAX_PERIOD_H {
            return None;
        }
        let passed = (self.start.start().unix() - period.start().unix()) / HOUR_S;
        let hour = usize::try_from(passed).ok()?;
        let mut hourly = [[None; MAX_PERIOD_H]; FAMILIES];
        for (served, amounts) in self.inputs.water.iter().zip(&mut hourly) {
            for (other, amount) in amounts.iter_mut().enumerate().take(hours) {
                let window = (self.number + other)
                    .checked_sub(hour)
                    .and_then(|number| served.at(number))
                    .filter(|window| window.period.duration_s() == HOUR_S);
                let voice = window.and_then(|window| self.window(spot, window).ok());
                *amount = voice.map(|voice| voice.values[0]);
            }
        }
        share(
            hour,
            hours,
            &hourly.each_ref().map(|amounts| &amounts[..hours]),
        )
    }

    /// Air of the family out of a run with levels, all ensembles have the grid of such one.
    /// Where a thermometer gives the temperature of the forecast, it is the base as well.
    pub(super) fn base(&self, spot: &Spot, family: Family) -> (Base<1>, Base<2>) {
        let mut found = (Err(Absent::NoRun), Err(Absent::NoRun));
        let runs = self.inputs.families[family as usize].iter();
        for &run in runs.filter(|&&run| self.inputs.runs[run].has_levels) {
            let next = self.local_of(spot, run, &self.at_start);
            prefer(&mut found.0, next.temperature);
            prefer(&mut found.1, next.wind);
            if found.0.is_ok() && found.1.is_ok() {
                break;
            }
        }
        if let Some(temperature) = self.thermometer(spot, family) {
            found.0 = temperature;
        }
        found
    }

    pub fn start(&self) -> UtcHour {
        self.start
    }

    /// Takes the mean wind of the place when it is known better than from the heights.
    fn gust(
        &self,
        spot: &Spot,
        family: usize,
        wind: Option<WindSpeed>,
    ) -> Result<GustVoice, Absent> {
        let served = &self.inputs.gusts[family];
        let window = served.at(self.number).ok_or(self.no_period(family))?;
        let hour = Interval::hour(self.start).map_err(|_| Absent::NoPeriod)?;
        let of_hour = |ms| {
            let speed = speed(ms)?;
            if window.is_moment {
                gust_of_hour(hour, &[], Some(speed))
            } else {
                gust_of_hour(hour, &[(window.period, speed)], None)
            }
        };
        let mut kind = GustKind::Proxy;
        // The gust adds to the wind of its own run.
        let voice = self.mean(spot, window.run, |node| {
            let gust = window.values.get(node).copied().flatten().and_then(of_hour);
            let gust = gust.ok_or(Missing::NotGiven)?;
            let air = self.at_start[window.run].get(node).and_then(Option::as_ref);
            let air = air.ok_or(Missing::NotGiven)?;
            let local = match wind {
                Some(value) => Estimate {
                    value,
                    flags: Flags::NONE,
                },
                None => {
                    let wind = air.column.wind(spot.ground + WIND_M)?;
                    wind.map(WindVector::speed)
                }
            };
            let moved = gust.moved(air.wind.ok_or(Missing::NotGiven)?, local.value);
            let moved = moved.ok_or(Missing::NotPhysical)?;
            kind = moved.kind;
            Ok(Estimate {
                value: [moved.speed.ms()],
                flags: local.flags,
            })
        })?;
        Ok(GustVoice { voice, kind })
    }

    /// Mean of a period around the place, no height changes it.
    fn window(&self, spot: &Spot, window: &Window) -> Result<Voice<1>, Absent> {
        self.mean(spot, window.run, |node| {
            let value = window.values.get(node).copied().flatten();
            value.map(|value| plain([value])).ok_or(Missing::NotGiven)
        })
    }

    fn mean<const N: usize>(
        &self,
        spot: &Spot,
        run: usize,
        mut value: impl FnMut(usize) -> Result<Estimate<[f64; N]>, Missing>,
    ) -> Result<Voice<N>, Absent> {
        let stencil = spot.stencil(self.inputs.runs[run].mesh);
        let stencil = stencil.ok_or(Absent::FarNodes)?;
        let mut mean = Mean::new(remark(stencil));
        for (slot, (node, weight)) in stencil.nodes().enumerate() {
            mean.add(slot, weight, value(node).map_err(Absent::Value));
        }
        mean.voice(run)
    }

    fn no_period(&self, family: usize) -> Absent {
        if self.inputs.families[family].is_empty() {
            Absent::NoRun
        } else {
            Absent::NoPeriod
        }
    }

    /// Joins the whole profiles of the families, the height of the place does not matter.
    fn line(&self, spot: &Spot, air: &AllAir, find: impl Fn(&Column) -> Crossing) -> Line {
        let mut columns = [(Crossing::UNKNOWN, 0.0); STENCIL_NODES * FAMILIES];
        let mut chosen = [None; FAMILIES];
        for ((own, chosen), columns) in self
            .inputs
            .families
            .iter()
            .zip(&mut chosen)
            .zip(columns.chunks_mut(STENCIL_NODES))
        {
            let runs = own.iter().filter(|&&run| self.inputs.runs[run].has_levels);
            for &run in runs {
                let Some(stencil) = spot.stencil(self.inputs.runs[run].mesh) else {
                    continue;
                };
                columns.fill((Crossing::UNKNOWN, 0.0));
                let mut known = 0.0;
                for (slot, (node, weight)) in columns.iter_mut().zip(stencil.nodes()) {
                    let air = air[run].get(node).and_then(Option::as_ref);
                    let crossing = air.map_or(Crossing::UNKNOWN, |air| find(&air.column));
                    if crossing.state() != SnowState::Unknown {
                        known += weight;
                    }
                    *slot = (crossing, weight);
                }
                if is_half(known, 1.0) {
                    *chosen = Some(run);
                    break;
                }
                columns.fill((Crossing::UNKNOWN, 0.0));
            }
        }
        Line {
            crossing: Crossing::joined(&mut columns, PROFILE_FAMILIES),
            runs: chosen,
        }
    }
}

/// A better run keeps its place, even its reason stays unless there is nothing in it.
fn prefer<const N: usize>(found: &mut Result<Voice<N>, Absent>, next: Result<Voice<N>, Absent>) {
    let is_empty = matches!(found, Err(Absent::NoRun | Absent::Value(Missing::NotGiven)));
    if is_empty || (found.is_err() && next.is_ok()) {
        *found = next;
    }
}

pub(super) fn remark(stencil: Stencil) -> Flags {
    if stencil.fit == Fit::Nearest {
        Flags::EXTRAPOLATED
    } else {
        Flags::NONE
    }
}

fn plain<const N: usize>(value: [f64; N]) -> Estimate<[f64; N]> {
    Estimate {
        value,
        flags: Flags::NONE,
    }
}

fn humidity(air: &Blend<3>) -> Option<f64> {
    let [temperature, vapour, _] = air.values?;
    relative_humidity(temperature, vapour)
}

fn speed_of(wind: Option<[f64; 2]>) -> Option<WindSpeed> {
    let [u, v] = wind?;
    Some(WindVector::new(u, v).ok()?.speed())
}

/// The only known one when the other is not.
fn stronger(one: Option<WindSpeed>, other: Option<WindSpeed>) -> Option<WindSpeed> {
    if one >= other { one } else { other }
}

/// Between two winds, or the only one that is known.
fn mixed(one: Option<[f64; 2]>, other: Option<[f64; 2]>, share: f64) -> Option<[f64; 2]> {
    match (one, other) {
        (Some([u, v]), Some([other_u, other_v])) => {
            Some([between(u, other_u, share), between(v, other_v, share)])
        }
        (one, other) => one.or(other),
    }
}

fn mixed_gust(
    wind: Option<WindSpeed>,
    one: Option<Gust>,
    other: Option<Gust>,
    share: f64,
) -> Option<Gust> {
    let gust = match (one, other) {
        (Some(one), Some(other)) => Gust {
            speed: speed(between(one.speed.ms(), other.speed.ms(), share))?,
            kind: if one.kind == other.kind {
                one.kind
            } else {
                GustKind::Proxy
            },
        },
        (one, other) => one.or(other)?,
    };
    Some(Gust {
        speed: wind.filter(|wind| *wind > gust.speed).unwrap_or(gust.speed),
        ..gust
    })
}

/// The gust of all families with the remarks about those that it is made of.
fn joined_gust(
    wind: Option<WindSpeed>,
    voices: &[Result<GustVoice, Absent>; FAMILIES],
) -> (Option<Gust>, Flags) {
    let gust = wind.and_then(|wind| gust_above(wind, voices));
    let kind = gust.map(|gust| gust.kind);
    let mut flags = Flags::NONE;
    let (mut present, mut used) = (0, 0);
    for one in voices.iter().flatten() {
        present += 1;
        if Some(one.kind) == kind {
            used += 1;
            flags |= one.voice.flags;
        }
    }
    flags |= completeness(present, used);
    if kind == Some(GustKind::Proxy) {
        flags |= Flags::PROXY;
    }
    (gust, flags)
}

fn gust_above(wind: WindSpeed, voices: &[Result<GustVoice, Absent>; FAMILIES]) -> Option<Gust> {
    let calm = Gust {
        speed: wind,
        kind: GustKind::Proxy,
    };
    let mut gusts = [calm; FAMILIES];
    let mut count = 0;
    for (slot, one) in gusts.iter_mut().zip(voices.iter().flatten()) {
        *slot = Gust {
            speed: speed(one.voice.values[0])?,
            kind: one.kind,
        };
        count += 1;
    }
    published_gust(wind, &gusts[..count])
}

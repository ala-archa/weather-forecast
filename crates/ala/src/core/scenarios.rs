//! Quantiles and probabilities out of all members of the ensembles.

use super::blend::Absent;
use super::column::Missing;
use super::forecast::{HOUR_S, HourAir, STENCIL_NODES, Spot, remark};
use super::interval::{Total, amount_over};
use super::moment::Series;
use super::snow::is_half;
use crate::domain::{Ensemble, Flags, Interval, TimeError, UtcSecond, WindSpeed};

const ENSEMBLES: usize = Ensemble::ALL.len();
/// Members of the largest ensemble.
const MOST: usize = Ensemble::IfsEns025.members();
const SCENARIOS: usize = Ensemble::Gefs025.members() + Ensemble::IfsEns025.members();
/// Sums of weights and thresholds are not exact.
const ROUNDING: f64 = 1e-6;

/// Values of one member at one node, in the units of [`super::Node`].
#[derive(Debug, Clone)]
pub struct Member {
    pub temperature: Series,
    /// Towards the east and towards the north.
    pub wind: [Series; 2],
    pub water: Vec<Total<()>>,
    /// Strongest gusts of the periods. A gust of a moment is not one of them.
    pub maxima: Vec<(Interval, WindSpeed)>,
}

/// One run of an ensemble.
#[derive(Debug, Clone)]
pub struct EnsembleRun {
    pub ensemble: Ensemble,
    pub start: UtcSecond,
    /// Position of its nodes among the meshes of the inputs.
    pub mesh: usize,
    /// In the order of the mesh, only the loaded ones are present. A node has all members,
    /// the control goes first.
    pub nodes: Vec<Option<Vec<Member>>>,
    /// Shortest periods that the source gives water for.
    pub water_periods: Vec<Interval>,
    /// Whether the source gives the strongest gust before each end of these periods.
    pub has_maxima: bool,
    /// Whether the run was loaded with the wind of its members. Without it the run is whole
    /// as well, but it says nothing about gusts.
    pub has_wind: bool,
}

impl EnsembleRun {
    /// Whether every member has all its values for these hours at every node, as far as
    /// the run goes. Otherwise an earlier run may help.
    pub fn is_whole(&self, hours: Interval) -> bool {
        let periods = self.water_periods.iter();
        let periods =
            periods.filter(|period| period.end() > hours.start() && period.start() < hours.end());
        self.nodes.iter().flatten().all(|members| {
            is_complete(self.ensemble, members)
                && members.iter().all(|member| {
                    periods.clone().all(|&period| {
                        let has_air = |time| {
                            let is_known = |one: &Series| one.at(time).is_some();
                            is_known(&member.temperature)
                                && (!self.has_wind || member.wind.iter().all(is_known))
                        };
                        let mut maxima = member.maxima.iter();
                        (!self.has_maxima || maxima.any(|(one, _)| one.end() == period.end()))
                            && has_air(period.start())
                            && has_air(period.end())
                            && amount_over(&(), period, &member.water).is_ok()
                    })
                })
        })
    }
}

fn is_complete(ensemble: Ensemble, members: &[Member]) -> bool {
    members.len() == ensemble.members()
}

/// What counts as an event of an hour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// In mm.
    pub wet: f64,
    /// In m/s.
    pub gust: f64,
}

/// Immutable runs of all ensembles.
#[derive(Debug)]
pub struct Ensembles {
    /// The later runs of an ensemble go first.
    runs: Vec<EnsembleRun>,
    thresholds: Thresholds,
}

impl Ensembles {
    pub fn new(runs: Vec<EnsembleRun>, thresholds: Thresholds) -> Self {
        Self { runs, thresholds }
    }

    pub fn runs(&self) -> &[EnsembleRun] {
        &self.runs
    }

    /// Prepares an hour for any number of places.
    pub fn hour<'a>(&'a self, air: &'a HourAir<'a>) -> Result<HourScenarios<'a>, TimeError> {
        let hour = Interval::hour(air.start())?;
        let runs = self.runs.iter().map(|run| RunHour::new(run, hour));
        Ok(HourScenarios {
            air,
            runs: runs.collect(),
            thresholds: self.thresholds,
        })
    }
}

/// Values of all members of a run during one hour.
#[derive(Debug)]
struct RunHour {
    ensemble: Ensemble,
    mesh: usize,
    /// Period with the hour that the source gives water for.
    period: Option<Interval>,
    has_wind: bool,
    nodes: Vec<Option<NodeHour>>,
}

/// By the member. Without a single one of them there is nothing.
#[derive(Debug)]
struct NodeHour {
    /// Difference from the median of the members.
    temperature: Option<Vec<[f64; 1]>>,
    /// Of the whole period.
    water: Option<Vec<[f64; 1]>>,
    /// Difference of the wind from the median and what the strongest gust of the hour adds
    /// to the wind of the member.
    gust: Option<Vec<[f64; 3]>>,
}

impl RunHour {
    fn new(run: &EnsembleRun, hour: Interval) -> Self {
        let mut periods = run.water_periods.iter().copied();
        let period = periods.find(|one| one.start() <= hour.start() && hour.end() <= one.end());
        let node = |members: &Option<Vec<Member>>| {
            let members = members.as_ref()?;
            is_complete(run.ensemble, members).then(|| NodeHour::new(members, hour, period))
        };
        Self {
            ensemble: run.ensemble,
            mesh: run.mesh,
            period,
            has_wind: run.has_wind,
            nodes: run.nodes.iter().map(node).collect(),
        }
    }
}

impl NodeHour {
    fn new(members: &[Member], hour: Interval, period: Option<Interval>) -> Self {
        let wind = |member: &Member| {
            let [u, v] = &member.wind;
            Some([u.at(hour.start())?, v.at(hour.start())?])
        };
        let excess = |member: &Member| {
            // The maximum of a longer period is never one of the hour.
            let gust = member.maxima.iter().find(|(period, _)| *period == hour)?;
            let [u, v] = wind(member)?;
            Some((gust.1.ms() - u.hypot(v)).max(0.0))
        };
        let gust = || {
            let winds = members.iter().map(wind).collect::<Option<Vec<_>>>()?;
            let more = members.iter().map(excess).collect::<Option<Vec<_>>>()?;
            let all = centred(winds).into_iter().zip(more);
            Some(all.map(|([du, dv], more)| [du, dv, more]).collect())
        };
        let water = |member: &Member| {
            let part = amount_over(&(), period?, &member.water).ok()?;
            Some([part.amount])
        };
        let all = members.iter();
        let temperature = all
            .clone()
            .map(|member| Some([member.temperature.at(hour.start())?]));
        Self {
            temperature: temperature.collect::<Option<Vec<_>>>().map(centred),
            water: all.map(water).collect(),
            gust: gust(),
        }
    }
}

/// Differences from the median, for every component by itself.
fn centred<const N: usize>(mut values: Vec<[f64; N]>) -> Vec<[f64; N]> {
    for axis in 0..N {
        let mut sorted: Vec<f64> = values.iter().map(|value| value[axis]).collect();
        sorted.sort_by(f64::total_cmp);
        // All ensembles have an odd number of members.
        let Some(&median) = sorted.get(sorted.len() / 2) else {
            continue;
        };
        for value in &mut values {
            value[axis] -= median;
        }
    }
    values
}

/// Where the scenarios of one ensemble have come from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnsembleVoice {
    /// Position of the run among the ensembles.
    pub run: usize,
    /// Run of the deterministic model that the differences are added to.
    pub base: Option<usize>,
    /// Nodes that have taken part, a bit for each in the order of the stencil.
    pub nodes: u8,
    pub flags: Flags,
}

/// A number out of the scenarios of all ensembles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scenarios<T> {
    /// `None` when no ensemble is complete.
    pub value: Option<T>,
    pub flags: Flags,
    /// In the order of [`Ensemble::ALL`].
    pub voices: [Result<EnsembleVoice, Absent>; ENSEMBLES],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointScenarios {
    /// Temperature in °C at the start of the hour: 10, 50 and 90 % of the weight.
    pub temperature: Scenarios<[f64; 3]>,
    /// Probability from 0 to 1 that enough water falls during the hour.
    pub wet: Scenarios<f64>,
    /// Probability from 0 to 1 of a strong gust during the hour. It is known only when a
    /// source has the maximum of exactly this hour.
    pub gust: Scenarios<f64>,
}

/// Members of one ensemble at a place.
struct Local<const N: usize> {
    voice: EnsembleVoice,
    values: [[f64; N]; MOST],
}

/// Ensembles during one hour.
#[derive(Debug)]
pub struct HourScenarios<'a> {
    air: &'a HourAir<'a>,
    runs: Vec<RunHour>,
    thresholds: Thresholds,
}

impl HourScenarios<'_> {
    /// Allocates nothing, it is called for every cell of the map.
    pub fn at(&self, spot: &Spot) -> PointScenarios {
        let bases = Ensemble::ALL.map(|one| self.air.base(spot, one.family()));
        let [mut temperature, mut wet, mut gust] = [Weighed::new(), Weighed::new(), Weighed::new()];
        for (ensemble, (base, wind)) in Ensemble::ALL.into_iter().zip(bases) {
            temperature.add(ensemble, || {
                let base = base?;
                let mut local = self.local(spot, ensemble, |node| node.temperature.as_deref())?;
                local.voice.base = Some(base.run);
                local.voice.flags |= base.flags;
                Ok((local.voice, local.values.map(|[one]| base.values[0] + one)))
            });
            wet.add(ensemble, || {
                let mut local = self.local(spot, ensemble, |node| node.water.as_deref())?;
                let period = self.runs[local.voice.run].period.ok_or(Absent::NoPeriod)?;
                let mut share = 1.0;
                if period.duration_s() != HOUR_S {
                    share = self.air.share(spot, period).ok_or(Absent::NoPeriod)?;
                    local.voice.flags |= Flags::DISAGGREGATED;
                }
                Ok((local.voice, local.values.map(|[amount]| amount * share)))
            });
            gust.add(ensemble, || {
                // An earlier run with wind would be an older forecast than all the others.
                let latest = self.runs.iter().find(|run| run.ensemble == ensemble);
                if latest.is_some_and(|run| !run.has_wind) {
                    return Err(Absent::NoWind);
                }
                let base = wind?;
                let local = self.local(spot, ensemble, |node| node.gust.as_deref());
                let mut local = local.map_err(|absent| match absent {
                    Absent::Value(Missing::NotGiven) => Absent::NoPeriod,
                    other => other,
                })?;
                local.voice.base = Some(base.run);
                local.voice.flags |= base.flags;
                let [u, v] = base.values;
                let gusts = local
                    .values
                    .map(|[du, dv, more]| (u + du).hypot(v + dv) + more);
                Ok((local.voice, gusts))
            });
        }
        PointScenarios {
            temperature: temperature.quantiles([0.1, 0.5, 0.9]),
            wet: wet.probability(self.thresholds.wet),
            gust: gust.probability(self.thresholds.gust),
        }
    }

    /// Members around the place from the latest run that has enough complete nodes.
    fn local<const N: usize>(
        &self,
        spot: &Spot,
        ensemble: Ensemble,
        values: impl Fn(&NodeHour) -> Option<&[[f64; N]]>,
    ) -> Result<Local<N>, Absent> {
        let mut absent = Absent::NoRun;
        let runs = self.runs.iter().enumerate();
        for (run, hour) in runs.filter(|(_, run)| run.ensemble == ensemble) {
            let Some(stencil) = spot.stencil(hour.mesh) else {
                absent = Absent::FarNodes;
                continue;
            };
            let mut found: [(f64, &[[f64; N]]); STENCIL_NODES] = [(0.0, &[]); STENCIL_NODES];
            let (mut whole, mut nodes) = (0.0, 0);
            for (slot, (node, weight)) in stencil.nodes().enumerate() {
                let node = hour.nodes.get(node).and_then(Option::as_ref);
                if let Some(members) = node.and_then(&values) {
                    found[slot] = (weight, members);
                    whole += weight;
                    nodes |= 1 << slot;
                }
            }
            if nodes == 0 {
                absent = Absent::Value(Missing::NotGiven);
                continue;
            }
            // The weights of a stencil make 1 together.
            if !is_half(whole, 1.0) {
                absent = Absent::FewNodes;
                continue;
            }
            let mut joined = [[0.0; N]; MOST];
            for (weight, members) in found {
                for (sum, member) in joined.iter_mut().zip(members) {
                    for (sum, value) in sum.iter_mut().zip(member) {
                        *sum += weight / whole * value;
                    }
                }
            }
            return Ok(Local {
                voice: EnsembleVoice {
                    run,
                    base: None,
                    nodes,
                    flags: remark(stencil),
                },
                values: joined,
            });
        }
        Err(absent)
    }
}

/// Scenarios of the ensembles with their weights. Every admitted ensemble has the same
/// weight, and it is shared equally by the members.
struct Weighed {
    /// The value and the weight inside of its ensemble.
    scenarios: [(f64, f64); SCENARIOS],
    count: usize,
    voices: [Result<EnsembleVoice, Absent>; ENSEMBLES],
}

impl Weighed {
    fn new() -> Self {
        Self {
            scenarios: [(0.0, 0.0); SCENARIOS],
            count: 0,
            voices: [Err(Absent::NoRun); ENSEMBLES],
        }
    }

    fn add(
        &mut self,
        ensemble: Ensemble,
        members: impl FnOnce() -> Result<(EnsembleVoice, [f64; MOST]), Absent>,
    ) {
        self.voices[ensemble as usize] = members().map(|(voice, values)| {
            let size = ensemble.members();
            let slots = self.scenarios[self.count..].iter_mut();
            for (slot, value) in slots.zip(&values[..size]) {
                *slot = (*value, 1.0 / size as f64);
            }
            self.count += size;
            voice
        });
    }

    fn finish<T>(self, value: impl FnOnce(&mut [(f64, f64)], f64) -> Option<T>) -> Scenarios<T> {
        let Self {
            mut scenarios,
            count,
            voices,
        } = self;
        let mut flags = Flags::NONE;
        for voice in voices.iter().flatten() {
            flags |= voice.flags;
        }
        let admitted = voices.iter().flatten().count();
        if admitted < ENSEMBLES {
            flags |= Flags::MISSING_INPUT;
        }
        if admitted == 1 {
            flags |= Flags::DEGRADED;
        }
        Scenarios {
            value: value(&mut scenarios[..count], admitted as f64),
            flags,
            voices,
        }
    }

    /// The first values that so much of the weight does not exceed.
    fn quantiles<const N: usize>(self, parts: [f64; N]) -> Scenarios<[f64; N]> {
        self.finish(|scenarios, whole| {
            scenarios.sort_unstable_by(|(one, _), (other, _)| one.total_cmp(other));
            let mut values = [0.0; N];
            for (slot, part) in values.iter_mut().zip(parts) {
                let mut sum = 0.0;
                let mut reached = scenarios.iter().filter(|(_, weight)| {
                    sum += weight / whole;
                    sum >= part - ROUNDING
                });
                *slot = reached.next()?.0;
            }
            Some(values)
        })
    }

    fn probability(self, threshold: f64) -> Scenarios<f64> {
        self.finish(|scenarios, whole| {
            let events = scenarios
                .iter()
                .filter(|(value, _)| *value >= threshold - ROUNDING);
            let sum: f64 = events.map(|(_, weight)| weight / whole).sum();
            (!scenarios.is_empty()).then_some(sum.min(1.0))
        })
    }
}

use std::sync::LazyLock;

use ala::domain::{SourceUnit as Unit, UtcSecond};
use ala::ingest::AIFS_COLUMN;

use super::super::grib::ECMWF;
use super::ifs::{TOP, geopotential_of_ground};
use super::*;

/// The model of ECMWF that has learned from data. The forecast may take its
/// temperature and nothing else, otherwise it is only compared with the others. It gives
/// neither gusts nor CAPE.
pub static AIFS025: LazyLock<Product> = LazyLock::new(|| Product {
    source: AIFS_COLUMN.source,
    grid: IFS025.grid,
    bases: IFS025.bases,
    window: None,
    provider: IFS025.provider,
    publisher: Publisher::Ecmwf {
        class: "ai",
        stream: "oper",
    },
    members: Members::None,
    control: None,
    run_period_h: RUN_PERIOD_H,
    parser: "aifs-1",
    centre: ECMWF,
    step_h: 6,
    path,
    surface: geopotential_of_ground(),
    variables: variables(),
    winds: &[],
});

/// Precipitation, snow and clouds are not in the units of IFS.
fn variables() -> Vec<Variable> {
    use Kind::{Instant, Total};
    let speed = Unit::MetrePerSecond;
    let water = Unit::KilogramPerSquareMetre;
    let light = Unit::JoulePerSquareMetre;
    let (kelvin, percent) = (Unit::Kelvin, Unit::Percent);
    let mut all = vec![
        variable("2t", AT_2_M, Instant, TEMPERATURE, kelvin, TEMPERATURES_K),
        variable("2d", AT_2_M, Instant, DEW_POINT, kelvin, DEW_POINTS_K),
        variable("sp", GROUND, Instant, PRESSURE, Unit::Pascal, PRESSURES_PA),
        variable("10u", AT_10_M, Instant, EASTWARD, speed, WINDS),
        variable("10v", AT_10_M, Instant, NORTHWARD, speed, WINDS),
        variable("tp", GROUND, Total, (0, 1, 52), water, (0.0, 5e3)),
        Variable {
            place: (Level::Surface, Some(TOP)),
            ..variable("tcc", COLUMN, Instant, (0, 6, 1), percent, (0.0, 100.0))
        },
        variable("ssrd", GROUND, Total, (0, 4, 7), light, (0.0, 5.2e8)),
        variable("sf", GROUND, Total, (0, 1, 53), water, (0.0, 5e3)),
    ];
    let (height, temperature) = (AIFS_COLUMN.height, AIFS_COLUMN.temperature);
    let names = [height, temperature, "q", "u", "v"];
    all.extend(profile(AIFS_COLUMN.levels_hpa, names));
    all
}

fn path(run: UtcSecond, lead_h: u32, _: Option<u8>) -> String {
    let (date, hour) = date_and_hour(run);
    format!("{date}/{hour}z/aifs-single/0p25/oper/{date}{hour}0000-{lead_h}h-oper-fc.grib2")
}

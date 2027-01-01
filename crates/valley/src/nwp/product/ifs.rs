use std::sync::LazyLock;

use ala::domain::{SourceUnit as Unit, UtcSecond};
use ala::ingest::{IFS_COLUMN, IFS_GRID};

use super::super::grib::ECMWF;
use super::*;

/// Between two files up to our last lead.
pub(super) const STEP_H: u32 = 3;
/// WMO table 4.5: the top of the atmosphere and the most unstable parcel of air.
pub(super) const TOP: Level = Level::Other(8);
const UNSTABLE_PARCEL: Level = Level::Other(17);

pub static IFS025: LazyLock<Product> = LazyLock::new(|| Product {
    source: IFS_COLUMN.source,
    grid: IFS_GRID,
    bases: &[
        "https://data.ecmwf.int/forecasts/",
        // Both are copies of the same bytes, but the one at AWS often asks to slow down.
        "https://storage.googleapis.com/ecmwf-open-data/",
        "https://ecmwf-forecasts.s3.eu-central-1.amazonaws.com/",
    ],
    window: None,
    provider: "ecmwf",
    publisher: Publisher::Ecmwf {
        class: "od",
        stream: "oper",
    },
    members: Members::None,
    control: None,
    run_period_h: RUN_PERIOD_H,
    parser: "ifs-1",
    centre: ECMWF,
    step_h: STEP_H,
    path,
    surface: geopotential_of_ground(),
    variables: variables(),
    winds: &[],
});

/// The levels of pressure have a geopotential of the same name.
pub(super) fn geopotential_of_ground() -> Variable {
    variable(
        "z",
        GROUND,
        Kind::Static,
        (0, 3, 4),
        Unit::SquareMetrePerSquareSecond,
        (-5e3, 8.8e4),
    )
}

fn variables() -> Vec<Variable> {
    use Kind::{Instant, Max, Total};
    let speed = Unit::MetrePerSecond;
    let water = Unit::MetreOfWater;
    let light = Unit::JoulePerSquareMetre;
    let energy = Unit::JoulePerKilogram;
    let (kelvin, share) = (Unit::Kelvin, Unit::Fraction);
    let mut all = vec![
        variable("2t", AT_2_M, Instant, TEMPERATURE, kelvin, TEMPERATURES_K),
        variable("2d", AT_2_M, Instant, DEW_POINT, kelvin, DEW_POINTS_K),
        variable("sp", GROUND, Instant, PRESSURE, Unit::Pascal, PRESSURES_PA),
        variable("10u", AT_10_M, Instant, EASTWARD, speed, WINDS),
        variable("10v", AT_10_M, Instant, NORTHWARD, speed, WINDS),
        // Up to +90 h it is the maximum of one hour, although the files are three hours
        // apart. Later it covers all three and has the other name.
        Variable {
            alias: Some("10fg3"),
            ..variable("10fg", AT_10_M, Max(&[1, 3]), GUST, speed, GUSTS)
        },
        variable("tp", GROUND, Total, (0, 1, 193), water, (0.0, 5.0)),
        Variable {
            place: (Level::Surface, Some(TOP)),
            ..variable("tcc", COLUMN, Instant, (0, 6, 192), share, (0.0, 1.0))
        },
        variable("lcc", GROUND, Instant, (0, 6, 193), share, (0.0, 1.0)),
        variable("ssrd", GROUND, Total, (0, 4, 7), light, (0.0, 5.2e8)),
        variable("sf", GROUND, Total, (0, 1, 198), water, (0.0, 5.0)),
        Variable {
            place: (UNSTABLE_PARCEL, None),
            ..variable("mucape", GROUND, Instant, CAPE, energy, CAPES)
        },
    ];
    let (height, temperature) = (IFS_COLUMN.height, IFS_COLUMN.temperature);
    let names = [height, temperature, "q", "u", "v"];
    all.extend(profile(IFS_COLUMN.levels_hpa, names));
    all
}

fn path(run: UtcSecond, lead_h: u32, _: Option<u8>) -> String {
    let (date, hour) = date_and_hour(run);
    format!("{date}/{hour}z/ifs/0p25/oper/{date}{hour}0000-{lead_h}h-oper-fc.grib2")
}

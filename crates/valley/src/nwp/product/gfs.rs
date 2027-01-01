use std::sync::LazyLock;

use ala::domain::{SourceUnit as Unit, UtcSecond};
use ala::ingest::GFS_COLUMN;

use super::super::grib::NCEP;
use super::*;

pub static GFS025: LazyLock<Product> = LazyLock::new(|| Product {
    source: GFS_COLUMN.source,
    grid: "0p25",
    bases: &["https://noaa-gfs-bdp-pds.s3.amazonaws.com/"],
    window: Some(Window {
        url: "https://nomads.ncep.noaa.gov/cgi-bin/filter_gfs_0p25.pl",
        parser: "gfs-window-1",
        // The sums are sent in sixteenths of a millimetre.
        constant_sum_error: 1.0 / 32.0,
    }),
    provider: "aws_noaa",
    publisher: Publisher::Noaa,
    members: Members::None,
    control: None,
    run_period_h: RUN_PERIOD_H,
    parser: "gfs-1",
    centre: NCEP,
    step_h: 1,
    path,
    surface: variable(
        GFS_COLUMN.height,
        GROUND,
        Kind::Static,
        HEIGHT,
        Unit::Metre,
        (-500.0, 9000.0),
    ),
    variables: variables(),
    winds: &[],
});

fn variables() -> Vec<Variable> {
    use Kind::{Instant, InstantOrMean, Sums, Window};
    let speed = Unit::MetrePerSecond;
    let water = Unit::KilogramPerSquareMetre;
    let flux = Unit::WattPerSquareMetre;
    let energy = Unit::JoulePerKilogram;
    let (kelvin, percent) = (Unit::Kelvin, Unit::Percent);
    let mut all = vec![
        variable("TMP", AT_2_M, Instant, TEMPERATURE, kelvin, TEMPERATURES_K),
        variable("DPT", AT_2_M, Instant, DEW_POINT, kelvin, DEW_POINTS_K),
        variable(
            "PRES",
            GROUND,
            Instant,
            PRESSURE,
            Unit::Pascal,
            PRESSURES_PA,
        ),
        variable("UGRD", AT_10_M, Instant, EASTWARD, speed, WINDS),
        variable("VGRD", AT_10_M, Instant, NORTHWARD, speed, WINDS),
        variable("GUST", GROUND, Instant, GUST, speed, GUSTS),
        variable("APCP", GROUND, Sums, (0, 1, 8), water, (0.0, 5e3)),
        variable("VIS", GROUND, Instant, (0, 19, 0), Unit::Metre, (0.0, 1e5)),
        variable("CAPE", GROUND, Instant, CAPE, energy, CAPES),
        variable(
            "TCDC",
            COLUMN,
            InstantOrMean,
            (0, 6, 1),
            percent,
            (0.0, 100.0),
        ),
        variable(
            "DSWRF",
            GROUND,
            Window(Statistic::Mean),
            (0, 4, 192),
            flux,
            (0.0, 1500.0),
        ),
    ];
    let (height, temperature) = (GFS_COLUMN.height, GFS_COLUMN.temperature);
    let names = [height, temperature, "SPFH", "UGRD", "VGRD"];
    all.extend(profile(GFS_COLUMN.levels_hpa, names));
    all
}

fn path(run: UtcSecond, lead_h: u32, _: Option<u8>) -> String {
    let (date, hour) = date_and_hour(run);
    format!("gfs.{date}/{hour}/atmos/gfs.t{hour}z.pgrb2.0p25.f{lead_h:03}")
}

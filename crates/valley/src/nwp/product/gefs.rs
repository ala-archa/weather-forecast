use std::sync::LazyLock;

use ala::domain::{SourceUnit as Unit, UtcSecond};

use super::super::grib::NCEP;
use super::*;

/// The ensemble of NOAA. It has no profiles in these files.
pub static GEFS025: LazyLock<Product> = LazyLock::new(|| Product {
    source: "gefs025",
    grid: "0p25",
    bases: &["https://noaa-gefs-pds.s3.amazonaws.com/"],
    window: None,
    provider: "aws_noaa",
    publisher: Publisher::Noaa,
    members: Members::Apart(30),
    control: None,
    run_period_h: ENSEMBLE_RUN_PERIOD_H,
    parser: "gefs-1",
    centre: NCEP,
    step_h: 3,
    path,
    // Of the control, all members have the same one. It is not that of GFS.
    surface: GFS025.surface.clone(),
    variables: variables(),
    winds: &["UGRD", "VGRD"],
});

fn variables() -> Vec<Variable> {
    let mut all: Vec<Variable> = GFS025
        .variables
        .iter()
        .filter(|one| {
            let is_aloft = matches!(one.level, domain::Level::PressureHpa(_));
            // Its gusts belong to a moment, nothing reads them.
            !is_aloft && ["TMP", "UGRD", "VGRD"].contains(&one.name)
        })
        .cloned()
        .collect();
    all.push(variable(
        "APCP",
        GROUND,
        // Unlike GFS there are no sums from the start of the run.
        Kind::Window(Statistic::Sum),
        (0, 1, 8),
        Unit::KilogramPerSquareMetre,
        (0.0, 5e3),
    ));
    all
}

fn path(run: UtcSecond, lead_h: u32, member: Option<u8>) -> String {
    let (date, hour) = date_and_hour(run);
    let member = match member.unwrap_or_default() {
        0 => "c00".to_owned(),
        number => format!("p{number:02}"),
    };
    format!("gefs.{date}/{hour}/atmos/pgrb2sp25/ge{member}.t{hour}z.pgrb2s.0p25.f{lead_h:03}")
}

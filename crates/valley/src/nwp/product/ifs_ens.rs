use std::sync::LazyLock;

use ala::domain::UtcSecond;
use ala::ingest::IFS_ENSEMBLE;

use super::super::grib::ECMWF;
use super::ifs::{STEP_H, geopotential_of_ground};
use super::*;

/// The ensemble of IFS. Its files had a control of their own until the spring of 2026,
/// now it is the deterministic run.
pub static IFS_ENS025: LazyLock<Product> = LazyLock::new(|| Product {
    source: IFS_ENSEMBLE,
    grid: IFS025.grid,
    bases: IFS025.bases,
    window: None,
    provider: IFS025.provider,
    publisher: Publisher::Ecmwf {
        class: "od",
        stream: "enfo",
    },
    members: Members::Together(50),
    control: Some(&*IFS025),
    run_period_h: ENSEMBLE_RUN_PERIOD_H,
    parser: "ifs-ens-1",
    centre: ECMWF,
    step_h: STEP_H,
    path,
    surface: geopotential_of_ground(),
    variables: IFS025
        .variables
        .iter()
        .filter(|one| ["2t", "10u", "10v", "10fg", "tp"].contains(&one.name))
        .cloned()
        .collect(),
    // The strongest gusts are not among them, the outings read those.
    winds: &["10u", "10v"],
});

fn path(run: UtcSecond, lead_h: u32, _: Option<u8>) -> String {
    let (date, hour) = date_and_hour(run);
    format!("{date}/{hour}z/ifs/0p25/enfo/{date}{hour}0000-{lead_h}h-enfo-ef.grib2")
}

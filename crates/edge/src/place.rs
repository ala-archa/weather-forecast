//! What the settings say about the area and the station, for the page and other programs.

use std::error::Error;

use ala::config::{EdgeSettings, Loaded};
use serde::Serialize;

/// Schema `Place` of `contracts/map.openapi.json`.
#[derive(Debug, Serialize)]
pub struct Place<'a> {
    pub area: Area<'a>,
    pub timezone: &'a str,
    pub grid: Grid,
    pub station: Station<'a>,
}

#[derive(Debug, Serialize)]
pub struct Area<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

/// Rows go from the north, columns from the west.
#[derive(Debug, Serialize)]
pub struct Grid {
    pub cols: u32,
    pub rows: u32,
    pub cell_m: u32,
}

#[derive(Debug, Serialize)]
pub struct Station<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub lat: f64,
    pub lon: f64,
    /// Of the station itself, the relief in its cell has another height.
    pub elevation_m: f64,
    pub row: u32,
    pub col: u32,
}

impl<'a> Place<'a> {
    pub fn new(config: &'a Loaded<EdgeSettings>) -> Result<Self, Box<dyn Error>> {
        let project = &config.project;
        let (area, station) = (&project.area, &project.station);
        let cell = project.station_cell()?;
        let cell = cell.ok_or("the station is outside of the area")?;
        Ok(Self {
            area: Area {
                id: &area.id,
                name: &area.name,
            },
            timezone: &project.timezone,
            grid: Grid {
                cols: area.cols,
                rows: area.rows,
                cell_m: area.pixel_m,
            },
            station: Station {
                id: &station.id,
                name: &station.name,
                lat: station.lat,
                lon: station.lon,
                elevation_m: station.elevation_m,
                row: cell.row(),
                col: cell.col(),
            },
        })
    }

    pub fn json(&self) -> serde_json::Result<String> {
        serde_json::to_string(self)
    }
}

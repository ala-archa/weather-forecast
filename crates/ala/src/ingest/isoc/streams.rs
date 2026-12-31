//! Series of the network that were looked at and may be used.
//!
//! Everything else stays out: the constant 8in1 of Golubin, the wind speed of Big
//! Ala-Archa and Tatyr that is always zero, and the rain counters whose units nobody
//! knows.

use crate::domain::{Gap, Pressure, PressureUnit, Reading, StationSeries, UtcSecond};

/// Name of the network as a source.
pub const ISOC: &str = "isoc";
const HOST: &str = "heidi";

/// Position from the map of the network. Nobody has measured it at the instruments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Site {
    pub name: &'static str,
    pub latitude: f64,
    pub longitude: f64,
    pub height_m: f64,
}

pub const GOLUBIN: Site = site("Golubin", 42.48362, 74.48301, 3399.0);
pub const BIG_ALA_ARCHA: Site = site("Big Ala-Archa", 42.482_513_888_9, 74.467_113_888_9, 2963.0);
pub const ADYGENE: Site = site("Adygene", 42.51116, 74.43896, 3638.0);
pub const BAITIK: Site = site("Baitik", 42.649_244_444_4, 74.496_361_111_1, 1586.0);
pub const TATYR: Site = site("Tatyr", 42.67, 74.652, 1516.0);

const fn site(name: &'static str, latitude: f64, longitude: f64, height_m: f64) -> Site {
    Site {
        name,
        latitude,
        longitude,
        height_m,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Quantity {
    /// In degrees Celsius.
    Temperature,
    /// At the station, in hPa.
    Pressure,
    /// In percent.
    Humidity,
    /// In m/s, over an unknown time.
    WindSpeed,
    /// In m/s, the largest one reported.
    Gust,
    /// In degrees, where the wind comes from.
    WindFrom,
}

impl Quantity {
    /// Unit in which the network sends it. The network itself does not tell: this is the
    /// one its values make sense in.
    pub fn sent_unit(self) -> &'static str {
        match self {
            Self::Temperature => "degC",
            Self::Pressure => "Pa",
            Self::Humidity => "percent",
            Self::WindSpeed | Self::Gust => "m_s",
            Self::WindFrom => "deg",
        }
    }

    /// Converts a sent value and refuses an impossible one.
    pub fn read(self, sent: Option<f64>) -> Reading<f64> {
        let Some(sent) = sent else {
            return Reading::Missing(Gap::Absent);
        };
        let value = match self {
            Self::Pressure => Pressure::new(sent, PressureUnit::Pa)
                .ok()
                .map(Pressure::hpa),
            _ => Some(sent),
        };
        let (low, high) = match self {
            Self::Temperature => (-70.0, 55.0),
            Self::Pressure => (450.0, 1100.0),
            Self::Humidity => (0.0, 100.0),
            Self::WindSpeed => (0.0, 90.0),
            Self::Gust => (0.0, 120.0),
            Self::WindFrom => (0.0, 360.0),
        };
        match value {
            Some(value) if (low..=high).contains(&value) => Reading::Valid(value),
            _ => Reading::Missing(Gap::Invalid),
        }
    }
}

/// When a series is used, `[from, until)`. The bounds are those of the archive: a gap
/// says nothing about whether the instrument was replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamPeriod {
    from_s: i64,
    until_s: Option<i64>,
}

impl StreamPeriod {
    pub const fn new(from_s: i64, until_s: Option<i64>) -> Self {
        Self { from_s, until_s }
    }

    pub fn contains(self, time: UtcSecond) -> bool {
        time.unix() >= self.from_s && self.until_s.is_none_or(|until| time.unix() < until)
    }

    /// Whether any part of `[from, to)` belongs to it.
    pub fn touches(self, (from, to): (UtcSecond, UtcSecond)) -> bool {
        to.unix() > self.from_s && self.until_s.is_none_or(|until| from.unix() < until)
    }
}

/// One approved series and the time in which it is one and the same instrument, as far
/// as anybody knows.
///
/// Its times are those at which the network has received the messages. When exactly the
/// instrument measured is not known.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stream {
    pub site: Site,
    pub channel: &'static str,
    pub host: &'static str,
    pub field: &'static str,
    pub quantity: Quantity,
    /// Counts the instruments of a site and a quantity, never joined with each other.
    pub sensor_epoch: u32,
    pub period: StreamPeriod,
}

impl Stream {
    /// Whether another quantity comes from the same device, as far as anybody knows.
    pub fn is_same_instrument(&self, other: &Self) -> bool {
        self.site == other.site
            && self.channel == other.channel
            && self.host == other.host
            && self.sensor_epoch == other.sensor_epoch
    }

    /// An instrument that says more about itself than the approved one is another one.
    pub fn is(&self, series: &StationSeries) -> bool {
        series.source.to_string() == ISOC
            && series.station == self.site.name
            && series.channel == self.channel
            && series.host == self.host
            && series.device.is_empty()
            && series.field == self.field
            && series.unit == self.quantity.sent_unit()
    }
}

const fn stream(
    site: Site,
    channel: &'static str,
    (field, quantity): (&'static str, Quantity),
    sensor_epoch: u32,
    period: (i64, Option<i64>),
) -> Stream {
    Stream {
        site,
        channel,
        host: HOST,
        field,
        quantity,
        sensor_epoch,
        period: StreamPeriod::new(period.0, period.1),
    }
}

const T: (&str, Quantity) = ("data_Temperature", Quantity::Temperature);
const P: (&str, Quantity) = ("data_Pressure", Quantity::Pressure);
const RH: (&str, Quantity) = ("data_Humidity", Quantity::Humidity);
const SPEED: (&str, Quantity) = ("data_Wind_ave", Quantity::WindSpeed);
const GUST: (&str, Quantity) = ("data_Wind_3sgust", Quantity::Gust);
const FROM: (&str, Quantity) = ("data_Dir_ave", Quantity::WindFrom);

const GOLUBIN_1: &str = "KG/golubina/brndsn/d/ws/helix";
const GOLUBIN_2: &str = "KG/golubina/brndsn/d/ws1/helix";
const GOLUBIN_WIND_1: &str = "KG/golubina/brndsn/d/ws/wind";
const GOLUBIN_WIND_2: &str = "KG/golubina/brndsn/d/ws1/wind";
const BIG: &str = "KG/bigalaarcha/sdstd/d/ws/s1000";
const ADYGENE_1: &str = "KG/adygene/brndsn/d/ws1/helix";
const ADYGENE_WIND: &str = "KG/adygene/brndsn/d/ws1/wind";
const BAITIK_1: &str = "KG/baitik/brndsn/d/ws1/helix";
const BAITIK_WIND: &str = "KG/baitik/brndsn/d/ws1/wind";
const TATYR_1: &str = "KG/tatyr/brndsn/d/ws1/helix";

/// 2026-08-26T09:10:19Z to 2026-10-21T20:19:41Z.
const GOLUBIN_1_TIME: (i64, Option<i64>) = (1_787_735_419, Some(1_792_613_982));
/// 2026-08-27T05:25:59Z to 2026-10-21T20:12:52Z.
const GOLUBIN_WIND_1_TIME: (i64, Option<i64>) = (1_787_808_359, Some(1_792_613_573));
/// Since 2026-12-15T06:10:44Z.
const GOLUBIN_2_TIME: (i64, Option<i64>) = (1_797_315_044, None);
/// Since 2026-11-03T09:14:55Z.
const GOLUBIN_WIND_2_TIME: (i64, Option<i64>) = (1_793_697_295, None);
/// Since 2026-09-08T09:57:04Z.
const BIG_TIME: (i64, Option<i64>) = (1_788_861_424, None);
/// Since 2026-08-21T13:53:14Z.
const ADYGENE_1_TIME: (i64, Option<i64>) = (1_787_320_394, None);
/// Since 2026-08-21T13:50:17Z.
const ADYGENE_WIND_TIME: (i64, Option<i64>) = (1_787_320_217, None);
/// Since 2026-10-26T09:32:37Z.
const BAITIK_1_TIME: (i64, Option<i64>) = (1_793_007_157, None);
/// Since 2026-10-26T09:37:08Z.
const BAITIK_WIND_TIME: (i64, Option<i64>) = (1_793_007_428, None);
/// Since 2026-10-26T09:33:08Z.
const TATYR_1_TIME: (i64, Option<i64>) = (1_793_007_188, None);

/// All approved series, the nearest sites first. Labels name the instruments by their
/// numbers here, so an entry never changes its meaning: a replaced instrument is a new
/// entry with the next number.
pub const STREAMS: &[Stream] = &[
    stream(GOLUBIN, GOLUBIN_1, T, 1, GOLUBIN_1_TIME),
    stream(GOLUBIN, GOLUBIN_1, P, 1, GOLUBIN_1_TIME),
    stream(GOLUBIN, GOLUBIN_1, RH, 1, GOLUBIN_1_TIME),
    stream(GOLUBIN, GOLUBIN_2, T, 2, GOLUBIN_2_TIME),
    stream(GOLUBIN, GOLUBIN_2, P, 2, GOLUBIN_2_TIME),
    stream(GOLUBIN, GOLUBIN_2, RH, 2, GOLUBIN_2_TIME),
    stream(GOLUBIN, GOLUBIN_WIND_1, SPEED, 1, GOLUBIN_WIND_1_TIME),
    stream(GOLUBIN, GOLUBIN_WIND_1, GUST, 1, GOLUBIN_WIND_1_TIME),
    stream(GOLUBIN, GOLUBIN_WIND_1, FROM, 1, GOLUBIN_WIND_1_TIME),
    stream(GOLUBIN, GOLUBIN_WIND_2, SPEED, 2, GOLUBIN_WIND_2_TIME),
    stream(GOLUBIN, GOLUBIN_WIND_2, GUST, 2, GOLUBIN_WIND_2_TIME),
    stream(GOLUBIN, GOLUBIN_WIND_2, FROM, 2, GOLUBIN_WIND_2_TIME),
    stream(BIG_ALA_ARCHA, BIG, T, 1, BIG_TIME),
    stream(BIG_ALA_ARCHA, BIG, P, 1, BIG_TIME),
    stream(BIG_ALA_ARCHA, BIG, RH, 1, BIG_TIME),
    stream(ADYGENE, ADYGENE_1, T, 1, ADYGENE_1_TIME),
    stream(ADYGENE, ADYGENE_1, P, 1, ADYGENE_1_TIME),
    stream(ADYGENE, ADYGENE_1, RH, 1, ADYGENE_1_TIME),
    stream(ADYGENE, ADYGENE_WIND, SPEED, 1, ADYGENE_WIND_TIME),
    stream(ADYGENE, ADYGENE_WIND, GUST, 1, ADYGENE_WIND_TIME),
    stream(ADYGENE, ADYGENE_WIND, FROM, 1, ADYGENE_WIND_TIME),
    stream(BAITIK, BAITIK_1, T, 1, BAITIK_1_TIME),
    stream(BAITIK, BAITIK_1, P, 1, BAITIK_1_TIME),
    stream(BAITIK, BAITIK_1, RH, 1, BAITIK_1_TIME),
    stream(BAITIK, BAITIK_WIND, SPEED, 1, BAITIK_WIND_TIME),
    stream(BAITIK, BAITIK_WIND, GUST, 1, BAITIK_WIND_TIME),
    stream(BAITIK, BAITIK_WIND, FROM, 1, BAITIK_WIND_TIME),
    stream(TATYR, TATYR_1, T, 1, TATYR_1_TIME),
    stream(TATYR, TATYR_1, P, 1, TATYR_1_TIME),
    stream(TATYR, TATYR_1, RH, 1, TATYR_1_TIME),
];

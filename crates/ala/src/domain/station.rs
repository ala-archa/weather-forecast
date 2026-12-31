use super::{Quality, SourceId, UtcInstant};

/// One field of one instrument, exactly as its network names it.
///
/// Another host, channel, device or unit is another series: nothing here says that they
/// measure the same.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StationSeries {
    pub source: SourceId,
    pub station: String,
    /// Topic, layer or whatever else the network divides a station into.
    pub channel: String,
    pub host: String,
    /// What else tells the instrument apart, empty if the network says nothing.
    pub device: String,
    pub field: String,
    /// Of the values as they came.
    pub unit: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StationSample {
    pub observed_at: UtcInstant,
    /// The source has told the time only to a millisecond.
    pub is_rounded: bool,
    pub value: Option<f64>,
    /// What the source says, without any judgement of the value.
    pub qc: Quality,
}

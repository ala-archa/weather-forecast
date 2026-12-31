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
    /// What else tells the instrument or its layer apart, empty if the network says
    /// nothing.
    pub device: String,
    pub field: String,
    /// Of the values as they came.
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StationSample {
    /// The end, if the measurement took some time.
    pub observed_at: UtcInstant,
    /// Where the time of a sum, a mean or an extreme begins. Absent for a moment and
    /// when the source does not tell, then the length of a sum is not known.
    pub since: Option<UtcInstant>,
    /// The source has told the time only to a millisecond.
    pub is_rounded: bool,
    pub value: Option<f64>,
    /// What the source says in words, mostly instead of a number.
    pub text: Option<String>,
    /// How the source names the message, if it does.
    pub message: Option<String>,
    /// What the source says, without any judgement of the value.
    pub qc: Quality,
}

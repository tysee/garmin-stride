//! src/history/swimming.rs defines the pool-swim breakdown of one activity: swum intervals,
//! their lengths, and the moving pace derived from reported distance and moving time.

/// What Garmin recorded for a whole swim, one interval or one pool length. A value Garmin
/// did not report stays `None`, never zero.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SwimEffort {
    /// Garmin's detected stroke in lower case, such as `freestyle` or `mixed`.
    pub stroke_type: Option<String>,
    pub distance_meters: Option<f64>,
    /// Time spent swimming, without rest at the wall.
    pub moving_seconds: Option<f64>,
    /// Recorded time at the wall. For an interval this includes the rest that follows it.
    pub rest_seconds: Option<f64>,
    pub strokes: Option<u32>,
    /// Seconds plus strokes for one length; an average over lengths for longer efforts.
    pub swolf: Option<f64>,
}

impl SwimEffort {
    /// Moving pace per 100 m; rest never counts, so it is unknown without a moving time.
    pub fn pace_seconds_per_100m(&self) -> Option<f64> {
        let distance = self.distance_meters.filter(|d| *d > 0.0)?;
        let moving = self.moving_seconds.filter(|s| *s > 0.0)?;
        Some(moving * 100.0 / distance)
    }
}

/// One swum interval and its active lengths in recorded order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SwimInterval {
    pub effort: SwimEffort,
    pub lengths: Vec<SwimEffort>,
}

/// A pool swim: totals for the activity and its intervals.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Swimming {
    pub pool_length_meters: Option<f64>,
    pub total: SwimEffort,
    pub intervals: Vec<SwimInterval>,
}

/// Garmin's activity type whose details carry a pool-swim breakdown.
pub const POOL_SWIM_SPORT: &str = "lap_swimming";

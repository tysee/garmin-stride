//! src/history/domain.rs defines local activity summaries, import periods and typed
//! history failures independently of transport, configuration, and storage frameworks.

use super::Swimming;
use chrono::{DateTime, Days, NaiveDate};

/// Summary of a recorded activity. Timestamp text uses normalized UTC RFC3339.
#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub garmin_id: String,
    pub name: String,
    pub sport: String,
    pub started_at: String,
    pub duration_seconds: f64,
    pub distance_meters: Option<f64>,
    /// Physiology Garmin returned with the summary during an import; local summary reads
    /// leave it `None` and read stored details separately.
    pub details: Option<ActivityDetails>,
}

/// Per-activity physiology exactly as Garmin reported it. A value Garmin did not report stays
/// `None`, never zero. Heart-rate zone times are seconds in zones 1..=5.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActivityDetails {
    pub avg_hr_bpm: Option<f64>,
    pub max_hr_bpm: Option<f64>,
    pub hr_zones_seconds: [Option<f64>; 5],
    pub calories_kcal: Option<f64>,
    pub aerobic_training_effect: Option<f64>,
    pub anaerobic_training_effect: Option<f64>,
    pub training_effect_label: Option<String>,
    pub training_load: Option<f64>,
    /// The Garmin workout this activity was recorded from, when Garmin links one.
    pub workout_id: Option<u64>,
    /// Pool-swim breakdown; only a read by ID of a `lap_swimming` activity fills it.
    pub swimming: Option<Swimming>,
}

impl ActivityDetails {
    /// Whether Garmin reported none of the supported values.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    /// Fill values a newer read did not report from an older one; a reported value wins.
    pub fn merged_over(self, older: &Self) -> Self {
        let mut zones = self.hr_zones_seconds;
        for (zone, old) in zones.iter_mut().zip(older.hr_zones_seconds) {
            *zone = zone.or(old);
        }
        Self {
            avg_hr_bpm: self.avg_hr_bpm.or(older.avg_hr_bpm),
            max_hr_bpm: self.max_hr_bpm.or(older.max_hr_bpm),
            hr_zones_seconds: zones,
            calories_kcal: self.calories_kcal.or(older.calories_kcal),
            aerobic_training_effect: self
                .aerobic_training_effect
                .or(older.aerobic_training_effect),
            anaerobic_training_effect: self
                .anaerobic_training_effect
                .or(older.anaerobic_training_effect),
            training_effect_label: self
                .training_effect_label
                .or_else(|| older.training_effect_label.clone()),
            training_load: self.training_load.or(older.training_load),
            workout_id: self.workout_id.or(older.workout_id),
            // One read describes the whole swim; intervals of two reads never mix.
            swimming: self.swimming.or_else(|| older.swimming.clone()),
        }
    }
}

/// Stored details of one activity and when they were imported.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredDetails {
    pub synced_at: String,
    pub details: ActivityDetails,
}

/// One stored activity with its details, if imported, and the full name of the library
/// workout its `workout_id` names, when that workout is in the local library.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityDetailsView {
    pub activity: Activity,
    pub details: Option<StoredDetails>,
    pub workout_name: Option<String>,
}

/// A newly imported activity counts as new (an `activity_created` event) only when it started
/// at most this many hours before the import, so a first import of a long period stays quiet.
pub const RECENT_ACTIVITY_HOURS: i64 = 48;

/// The number of activity summaries currently stored locally.
#[derive(Debug, PartialEq)]
pub struct HistorySummary {
    pub activity_count: u64,
    pub last_sync: Option<SyncSummary>,
}

/// Failures that callers can distinguish without matching error strings.
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("limit must be between 1 and {max}")]
    InvalidLimit { max: usize },
    #[error("start date must not be after end date")]
    InvalidPeriod,
    #[error("{0}")]
    InvalidQuery(&'static str),
    #[error("Garmin request failed: {0}")]
    Upstream(String),
    #[error("activity is not stored locally; sync activities first")]
    NotStored,
    #[error("local history storage is unavailable")]
    Storage(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Optional inclusive UTC dates, exact sport and literal name substring for local searches.
#[derive(Clone, Debug)]
pub struct ActivityQuery {
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub sport: Option<String>,
    pub name: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

/// One bounded page and its matching count, read from the same local snapshot.
#[derive(Debug)]
pub struct ActivitySearchPage {
    pub activities: Vec<Activity>,
    pub total: u64,
}

/// Scope of the last fully successful import: one recent page, or a whole period whose
/// pages were requested `requested_limit` at a time.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncSummary {
    pub completed_at: String,
    pub requested_limit: u32,
    pub received_count: u32,
}

/// Progress of a period import after each committed page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PeriodProgress {
    pub pages: u32,
    pub saved: u64,
}

/// Outcome of a period import: every page up to `progress` is saved; `completed` is set
/// only when the whole period was imported and recorded as the last successful sync.
#[derive(Debug, PartialEq)]
pub struct PeriodSync {
    pub progress: PeriodProgress,
    pub completed: Option<SyncSummary>,
}

/// An inclusive range of activity local start dates, the way Garmin filters them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActivityPeriod {
    start: NaiveDate,
    end: NaiveDate,
}

impl ActivityPeriod {
    pub fn new(start: NaiveDate, end: NaiveDate) -> Result<Self, HistoryError> {
        if end < start {
            return Err(HistoryError::InvalidPeriod);
        }
        Ok(Self { start, end })
    }
    pub fn start(&self) -> NaiveDate {
        self.start
    }
    pub fn end(&self) -> NaiveDate {
        self.end
    }
    /// Whether a stored UTC start can belong to this local-date period; local time is
    /// within one calendar day of UTC everywhere.
    pub fn admits(&self, started_at: &str) -> bool {
        let Ok(started) = DateTime::parse_from_rfc3339(started_at) else {
            return false;
        };
        let date = started.date_naive();
        let first = self
            .start
            .checked_sub_days(Days::new(1))
            .unwrap_or(self.start);
        let last = self.end.checked_add_days(Days::new(1)).unwrap_or(self.end);
        (first..=last).contains(&date)
    }
}

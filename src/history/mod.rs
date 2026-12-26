//! src/history/mod.rs is the history feature's public boundary, exposing domain
//! records, bounded read and period-import use cases, and its SQLite adapter.

mod domain;
mod service;
mod sqlite;
mod sqlite_details;
mod sqlite_write;
mod swimming;

pub use domain::{
    Activity, ActivityDetails, ActivityDetailsView, ActivityPeriod, ActivityQuery,
    ActivitySearchPage, HistoryError, HistorySummary, PeriodProgress, PeriodSync,
    RECENT_ACTIVITY_HOURS, StoredDetails, SyncSummary,
};
pub use service::{
    ActivityDetailsSource, ActivityPageSource, ActivityPeriodSource, ActivitySource,
    HistoryRepository, HistoryService, HistoryWrite,
};
pub use sqlite::SqliteHistory;
pub use swimming::{POOL_SWIM_SPORT, SwimEffort, SwimInterval, Swimming};

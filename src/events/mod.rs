//! src/events/mod.rs is the event journal's public boundary: short, personal-data-free facts
//! detected while data is stored (transactional outbox), their pure detection rules, and the
//! SQLite adapter that records them in the caller's transaction and serves bounded reads.

mod detect;
mod domain;
mod sqlite;

pub use detect::{CoachEntry, DaySignals, coach_schedule_changed, health_day_events};
pub use domain::{
    CredentialKind, Event, EventData, EventState, EventType, MAX_EVENT_PAGE, NewEvent,
    RETENTION_DAYS,
};
pub use sqlite::{CredentialState, SqliteEvents, record};

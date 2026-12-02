//! src/history/sqlite_write.rs implements the sync transaction port using SQLite.
//! The use case chooses the boundary; dropping the connection rolls back unfinished work.

use super::{Activity, ActivityDetails, HistoryError, HistoryWrite, SqliteHistory, SyncSummary};
use anyhow::Result;
use rusqlite::{Connection, OpenFlags, params};

pub(super) fn begin(history: &SqliteHistory) -> Result<Box<dyn HistoryWrite>, HistoryError> {
    let connection = history
        .connection_with_flags(OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(storage)?;
    connection
        .execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| storage(e.into()))?;
    Ok(Box::new(WriteTransaction { connection }))
}

struct WriteTransaction {
    connection: Connection,
}

fn storage(error: anyhow::Error) -> HistoryError {
    HistoryError::Storage(error.into())
}

impl HistoryWrite for WriteTransaction {
    fn upsert(&mut self, activities: &[Activity], synced_at: &str) -> Result<(), HistoryError> {
        let mut statement = self.connection.prepare_cached(
            "INSERT INTO activities (garmin_id, name, sport, started_at, duration_seconds, distance_meters)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(garmin_id) DO UPDATE SET
             name=excluded.name, sport=excluded.sport, started_at=excluded.started_at,
             duration_seconds=excluded.duration_seconds, distance_meters=excluded.distance_meters"
        ).map_err(|e| storage(e.into()))?;
        let mut exists = self
            .connection
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM activities WHERE garmin_id = ?1)")
            .map_err(|e| storage(e.into()))?;
        let mut created = Vec::new();
        for activity in activities {
            let known: bool = exists
                .query_row([&activity.garmin_id], |r| r.get(0))
                .map_err(|e| storage(e.into()))?;
            if !known {
                created.push(activity);
            }
            statement
                .execute(params![
                    activity.garmin_id,
                    activity.name,
                    activity.sport,
                    activity.started_at,
                    activity.duration_seconds,
                    activity.distance_meters
                ])
                .map_err(|e| storage(e.into()))?;
            if let Some(details) = &activity.details {
                super::sqlite_details::write(
                    &self.connection,
                    &activity.garmin_id,
                    details,
                    synced_at,
                )
                .map_err(storage)?;
            }
        }
        drop((statement, exists));
        // The outbox row commits with the activity: a rollback drops both.
        for activity in created {
            if let Some(event) = created_event(activity, synced_at) {
                crate::events::record(&self.connection, &event).map_err(storage)?;
            }
        }
        Ok(())
    }
    fn put_details(
        &mut self,
        garmin_id: &str,
        details: &ActivityDetails,
        synced_at: &str,
    ) -> Result<(), HistoryError> {
        super::sqlite_details::write(&self.connection, garmin_id, details, synced_at)
            .map_err(storage)
    }
    fn record_sync(&mut self, summary: &SyncSummary) -> Result<(), HistoryError> {
        self.connection
            .execute(
                "INSERT INTO sync_state VALUES (1, ?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET
             completed_at=excluded.completed_at, requested_limit=excluded.requested_limit,
             received_count=excluded.received_count",
                params![
                    summary.completed_at,
                    summary.requested_limit,
                    summary.received_count
                ],
            )
            .map_err(|e| storage(e.into()))?;
        Ok(())
    }
    fn commit(self: Box<Self>) -> Result<(), HistoryError> {
        self.connection
            .execute_batch("COMMIT")
            .map_err(|e| storage(e.into()))
    }
}

/// `activity_created` for an activity first stored by this import, when it started recently
/// enough to be news: a first import of a long period stays quiet.
fn created_event(activity: &Activity, synced_at: &str) -> Option<crate::events::NewEvent> {
    use chrono::DateTime;
    let started = DateTime::parse_from_rfc3339(&activity.started_at).ok()?;
    let now = DateTime::parse_from_rfc3339(synced_at).ok()?;
    let age = now.signed_duration_since(started);
    (age <= chrono::Duration::hours(super::RECENT_ACTIVITY_HOURS)).then(|| {
        crate::events::NewEvent::activity_created(
            &activity.garmin_id,
            &activity.sport,
            &started.date_naive().to_string(),
            synced_at,
        )
    })
}

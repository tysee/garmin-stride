//! src/scheduler/sqlite.rs keeps one profile's background-sync state in its database: the last
//! and next tick, the mode, consecutive failures, a short error code, the last Coach import and
//! the last day whose daily summary was refreshed after it ended.

use crate::config::DatabaseSettings;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::time::Duration;

/// What the scheduler last recorded for this profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SchedulerState {
    pub last_tick_at: Option<String>,
    pub next_tick_at: Option<String>,
    pub mode: String,
    /// A short code such as `garmin_unavailable`; never Garmin text, paths or credentials.
    pub last_error: Option<String>,
    pub failures: u32,
    pub last_coach_at: Option<String>,
    /// The local date whose due-workout check already ran.
    pub due_checked_on: Option<String>,
    /// The local date (yesterday at the time) whose final read, after today's sleep, is done.
    pub settled_on: Option<String>,
    /// The local date (yesterday at the time) read once without a sleep record.
    pub fallback_read_on: Option<String>,
}

/// The scheduler state of one profile database the caller opened with `SqliteHistory::open`.
#[derive(Clone)]
pub struct SqliteScheduler {
    settings: DatabaseSettings,
}
impl SqliteScheduler {
    pub fn attach(settings: DatabaseSettings) -> Self {
        Self { settings }
    }
    fn connection(&self, write: bool) -> Result<Connection> {
        crate::private_fs::database(&self.settings.path, false)?;
        let flags = if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let connection = Connection::open_with_flags(
            &self.settings.path,
            flags | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .context("opening profile database; run init first")?;
        connection.busy_timeout(Duration::from_millis(self.settings.busy_timeout_ms))?;
        Ok(connection)
    }
    pub fn load(&self) -> Result<Option<SchedulerState>> {
        Ok(self
            .connection(false)?
            .query_row(
                "SELECT last_tick_at, next_tick_at, mode, last_error, failures, last_coach_at,
                 due_checked_on, settled_on,
                 fallback_read_on FROM scheduler_state WHERE id = 1",
                [],
                |r| {
                    Ok(SchedulerState {
                        last_tick_at: r.get(0)?,
                        next_tick_at: r.get(1)?,
                        mode: r.get(2)?,
                        last_error: r.get(3)?,
                        failures: r.get(4)?,
                        last_coach_at: r.get(5)?,
                        due_checked_on: r.get(6)?,
                        settled_on: r.get(7)?,
                        fallback_read_on: r.get(8)?,
                    })
                },
            )
            .optional()?)
    }
    pub fn save(&self, state: &SchedulerState) -> Result<()> {
        ensure!(
            state.last_error.as_ref().is_none_or(|code| code.len() <= 64
                && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')),
            "scheduler error must be a short code"
        );
        self.connection(true)?.execute(
            "INSERT INTO scheduler_state VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET last_tick_at = excluded.last_tick_at,
             next_tick_at = excluded.next_tick_at, mode = excluded.mode,
             last_error = excluded.last_error, failures = excluded.failures,
             last_coach_at = excluded.last_coach_at, due_checked_on = excluded.due_checked_on,
             settled_on = excluded.settled_on, fallback_read_on = excluded.fallback_read_on",
            params![
                state.last_tick_at,
                state.next_tick_at,
                state.mode,
                state.last_error,
                state.failures,
                state.last_coach_at,
                state.due_checked_on,
                state.settled_on,
                state.fallback_read_on
            ],
        )?;
        Ok(())
    }
}

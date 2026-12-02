//! src/events/sqlite.rs records events inside the caller's SQLite transaction and serves the
//! journal: ordered pages, delivery state changes, retry, prune and the expired-credential
//! episodes that pause background Garmin work. Event IDs are 128 random bits.

use super::{
    CredentialKind, Event, EventData, EventState, EventType, MAX_EVENT_PAGE, NewEvent,
    RETENTION_DAYS,
};
use crate::config::DatabaseSettings;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use std::time::Duration;

/// Insert one event in the caller's transaction; `false` when the fact was already recorded.
pub fn record(connection: &Connection, event: &NewEvent) -> Result<bool> {
    let data = serde_json::to_string(&event.data).context("encoding event payload")?;
    ensure!(data.len() <= 1024, "event payload exceeds 1 KiB");
    let inserted = connection
        .execute(
            "INSERT INTO events (event_id, type, dedupe_key, occurred_at, date, data, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending') ON CONFLICT(dedupe_key) DO NOTHING",
            params![
                random_id()?,
                event.kind.as_str(),
                event.dedupe_key,
                event.occurred_at,
                event.date,
                data
            ],
        )
        .context("recording event")?;
    Ok(inserted == 1)
}

/// 128 random bits as lowercase hex, from the operating system's generator.
fn random_id() -> Result<String> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("system random generator unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

const COLUMNS: &str = "seq, event_id, type, occurred_at, date, data, state, attempts, next_attempt_at, last_status, delivered_at";

fn event(row: &Row<'_>) -> rusqlite::Result<Event> {
    let invalid = |index: usize, message: &'static str| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            message.into(),
        )
    };
    let kind: String = row.get(2)?;
    let data: String = row.get(5)?;
    let state: String = row.get(6)?;
    Ok(Event {
        seq: row.get::<_, i64>(0)? as u64,
        event_id: row.get(1)?,
        kind: EventType::parse(&kind).ok_or_else(|| invalid(2, "unknown event type"))?,
        occurred_at: row.get(3)?,
        date: row.get(4)?,
        data: serde_json::from_str::<EventData>(&data)
            .map_err(|_| invalid(5, "invalid event payload"))?,
        state: EventState::parse(&state).ok_or_else(|| invalid(6, "unknown event state"))?,
        attempts: row.get(7)?,
        next_attempt_at: row.get(8)?,
        last_status: row.get(9)?,
        delivered_at: row.get(10)?,
    })
}

/// One credential's expiry episode as last recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialState {
    pub episode: u64,
    pub expired: bool,
    pub fingerprint: Option<String>,
}

/// Event journal of one profile database.
#[derive(Clone)]
pub struct SqliteEvents {
    settings: DatabaseSettings,
}
impl SqliteEvents {
    /// Bind to a profile database the caller already opened with `SqliteHistory::open`.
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
        connection.pragma_update(None, "cache_size", -i64::from(self.settings.cache_kib))?;
        Ok(connection)
    }
    /// Events after `after_seq` in ascending order, at most `limit` (1..=100).
    pub fn page(
        &self,
        after_seq: u64,
        limit: usize,
        state: Option<EventState>,
    ) -> Result<Vec<Event>> {
        ensure!(
            (1..=MAX_EVENT_PAGE).contains(&limit),
            "event page size must be 1..={MAX_EVENT_PAGE}"
        );
        let after = i64::try_from(after_seq).context("event sequence out of range")?;
        let db = self.connection(false)?;
        let mut query = db.prepare(&format!(
            "SELECT {COLUMNS} FROM events WHERE seq > ?1 AND (?2 IS NULL OR state = ?2)
             ORDER BY seq LIMIT ?3"
        ))?;
        let rows = query.query_map(
            params![after, state.map(EventState::as_str), limit as i64],
            event,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    /// One event by sequence number.
    pub fn get(&self, seq: u64) -> Result<Option<Event>> {
        Ok(self
            .connection(false)?
            .query_row(
                &format!("SELECT {COLUMNS} FROM events WHERE seq = ?1"),
                [i64::try_from(seq)?],
                event,
            )
            .optional()?)
    }
    /// Whether a fact was already recorded (and not yet pruned).
    pub fn exists(&self, dedupe_key: &str) -> Result<bool> {
        Ok(self.connection(false)?.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE dedupe_key = ?1)",
            [dedupe_key],
            |r| r.get(0),
        )?)
    }
    /// Whether Stride itself changed the Coach calendar after `at` (RFC 3339 UTC).
    pub fn stride_coach_change_since(&self, at: &str) -> Result<bool> {
        Ok(self.connection(false)?.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE type = 'coach_schedule_changed'
             AND json_extract(data, '$.origin') = 'stride' AND occurred_at > ?1)",
            [at],
            |r| r.get(0),
        )?)
    }
    /// Record one event in its own transaction; `false` when the fact already exists.
    pub fn record_one(&self, event: &NewEvent) -> Result<bool> {
        let mut db = self.connection(true)?;
        let tx = db.transaction()?;
        let inserted = record(&tx, event)?;
        tx.commit()?;
        Ok(inserted)
    }
    /// Pending events due at `now` (no next attempt yet, or its time has come), oldest first.
    pub fn due(&self, now: &str, limit: usize) -> Result<Vec<Event>> {
        let db = self.connection(false)?;
        let mut query = db.prepare(&format!(
            "SELECT {COLUMNS} FROM events WHERE state = 'pending'
             AND (next_attempt_at IS NULL OR next_attempt_at <= ?1) ORDER BY seq LIMIT ?2"
        ))?;
        let rows = query.query_map(params![now, limit.min(MAX_EVENT_PAGE) as i64], event)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    /// Close a pending event as delivered; a delivered event is never sent again.
    pub fn delivered(&self, seq: u64, status: u16, at: &str) -> Result<()> {
        self.update(
            "UPDATE events SET state = 'delivered', attempts = attempts + 1, last_status = ?2,
             delivered_at = ?3, next_attempt_at = NULL WHERE seq = ?1 AND state = 'pending'",
            params![i64::try_from(seq)?, status, at],
        )
    }
    /// Count a failed attempt and schedule the next one.
    pub fn retry_later(&self, seq: u64, status: Option<u16>, next_at: &str) -> Result<()> {
        self.update(
            "UPDATE events SET attempts = attempts + 1, last_status = ?2, next_attempt_at = ?3
             WHERE seq = ?1 AND state = 'pending'",
            params![i64::try_from(seq)?, status, next_at],
        )
    }
    /// Stop delivering an event: `dead` after a refusal or the last attempt, `expired` when it
    /// grew too old. `attempted` counts the request that led to this decision, if one was sent.
    pub fn close(
        &self,
        seq: u64,
        state: EventState,
        status: Option<u16>,
        attempted: bool,
    ) -> Result<()> {
        ensure!(
            matches!(state, EventState::Dead | EventState::Expired),
            "only dead or expired closes an event"
        );
        self.update(
            "UPDATE events SET state = ?2, attempts = attempts + ?4,
             last_status = coalesce(?3, last_status), next_attempt_at = NULL
             WHERE seq = ?1 AND state = 'pending'",
            params![
                i64::try_from(seq)?,
                state.as_str(),
                status,
                i64::from(attempted)
            ],
        )
    }
    /// Queue a dead or expired event (or a pending one) again from its first attempt.
    pub fn retry(&self, seq: u64) -> Result<bool> {
        let changed = self.connection(true)?.execute(
            "UPDATE events SET state = 'pending', attempts = 0, next_attempt_at = NULL,
             last_status = NULL WHERE seq = ?1 AND state != 'delivered'",
            [i64::try_from(seq)?],
        )?;
        Ok(changed == 1)
    }
    /// Delete events older than the retention window; returns how many were removed.
    pub fn prune(&self, now: chrono::DateTime<chrono::Utc>) -> Result<usize> {
        let cutoff = (now - chrono::Duration::days(RETENTION_DAYS))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        Ok(self
            .connection(true)?
            .execute("DELETE FROM events WHERE occurred_at < ?1", [cutoff])?)
    }
    fn update(&self, sql: &str, values: impl rusqlite::Params) -> Result<()> {
        let changed = self.connection(true)?.execute(sql, values)?;
        ensure!(changed == 1, "event is no longer pending");
        Ok(())
    }
    /// The last recorded state of one credential.
    pub fn credential(&self, kind: CredentialKind) -> Result<Option<CredentialState>> {
        Ok(self
            .connection(false)?
            .query_row(
                "SELECT episode, expired, fingerprint FROM garmin_credential_state WHERE kind = ?1",
                [kind.as_str()],
                |r| {
                    Ok(CredentialState {
                        episode: r.get::<_, i64>(0)? as u64,
                        expired: r.get(1)?,
                        fingerprint: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }
    /// Mark a credential expired and record `garmin_session_expired` once per episode, in one
    /// transaction. `fingerprint` describes the credential file so a later change (login, new
    /// key) can be noticed. Returns the new episode, or `None` when it was already expired.
    pub fn credential_failed(
        &self,
        kind: CredentialKind,
        fingerprint: Option<&str>,
        at: &str,
    ) -> Result<Option<u64>> {
        let mut db = self.connection(true)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: Option<(i64, bool)> = tx
            .query_row(
                "SELECT episode, expired FROM garmin_credential_state WHERE kind = ?1",
                [kind.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if current.is_some_and(|(_, expired)| expired) {
            // Same episode: remember the file that failed so only a newer one is retried.
            tx.execute(
                "UPDATE garmin_credential_state SET fingerprint = ?2 WHERE kind = ?1",
                params![kind.as_str(), fingerprint],
            )?;
            tx.commit()?;
            return Ok(None);
        }
        let episode = current.map_or(1, |(episode, _)| episode + 1);
        tx.execute(
            "INSERT INTO garmin_credential_state VALUES (?1, ?2, 1, ?3, ?4)
             ON CONFLICT(kind) DO UPDATE SET episode = excluded.episode, expired = 1,
             fingerprint = excluded.fingerprint, changed_at = excluded.changed_at",
            params![kind.as_str(), episode, fingerprint, at],
        )?;
        record(
            &tx,
            &NewEvent::garmin_session_expired(kind, episode as u64, at),
        )?;
        tx.commit()?;
        Ok(Some(episode as u64))
    }
    /// The credential worked again (login, renewed token or new key): close its episode.
    pub fn credential_ok(&self, kind: CredentialKind, at: &str) -> Result<()> {
        self.connection(true)?.execute(
            "UPDATE garmin_credential_state SET expired = 0, changed_at = ?2
             WHERE kind = ?1 AND expired = 1",
            params![kind.as_str(), at],
        )?;
        Ok(())
    }
}

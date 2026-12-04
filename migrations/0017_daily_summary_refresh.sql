-- migrations/0017_daily_summary_refresh.sql lets the journal record `daily_summary_updated`
-- (yesterday's stored daily totals changed when they were read again) and remembers, per
-- profile, which day the background scheduler last read again after it ended. SQLite cannot alter a
-- CHECK constraint, so the events table is rebuilt with its rows, indexes and AUTOINCREMENT
-- counter: a reader's after_seq cursor stays valid and pruned sequence numbers are not reused.
CREATE TABLE events_new (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE CHECK (length(event_id) = 32),
    type TEXT NOT NULL CHECK (type IN ('activity_created', 'sleep_synced', 'weight_recorded',
        'daily_summary_updated', 'coach_schedule_changed', 'workout_due_no_activity',
        'garmin_session_expired')),
    dedupe_key TEXT NOT NULL UNIQUE,
    occurred_at TEXT NOT NULL,
    date TEXT,
    data TEXT NOT NULL CHECK (json_valid(data)),
    state TEXT NOT NULL CHECK (state IN ('pending', 'delivered', 'dead', 'expired')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at TEXT,
    last_status INTEGER,
    delivered_at TEXT
) STRICT;
INSERT INTO events_new (seq, event_id, type, dedupe_key, occurred_at, date, data, state,
    attempts, next_attempt_at, last_status, delivered_at)
SELECT seq, event_id, type, dedupe_key, occurred_at, date, data, state,
    attempts, next_attempt_at, last_status, delivered_at FROM events;
DELETE FROM sqlite_sequence WHERE name = 'events_new';
INSERT INTO sqlite_sequence (name, seq) SELECT 'events_new', seq FROM sqlite_sequence
    WHERE name = 'events';
DROP TABLE events;
ALTER TABLE events_new RENAME TO events;
CREATE INDEX events_pending ON events(next_attempt_at) WHERE state = 'pending';
CREATE INDEX events_occurred ON events(occurred_at);

-- The local date (yesterday at the time) whose whole day the scheduler read again after the
-- night: settled_on once today's sleep was synced (final), fallback_read_on when the morning
-- windows closed without a sleep record (a later sleep still earns the final read).
ALTER TABLE scheduler_state ADD COLUMN settled_on TEXT;
ALTER TABLE scheduler_state ADD COLUMN fallback_read_on TEXT;

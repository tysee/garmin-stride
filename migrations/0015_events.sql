-- migrations/0015_events.sql adds the transactional outbox: short facts ("a new activity",
-- "woke up", "weighed in", "Coach schedule changed") written in the same transaction as the
-- data that revealed them. dedupe_key makes one fact one event; delivery state belongs to the
-- webhook sender. garmin_credential_state remembers an expired Garmin credential episode so a
-- background caller stops using it until the credential changes.
CREATE TABLE events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE CHECK (length(event_id) = 32),
    type TEXT NOT NULL CHECK (type IN ('activity_created', 'sleep_synced', 'weight_recorded',
        'coach_schedule_changed', 'workout_due_no_activity', 'garmin_session_expired')),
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
CREATE INDEX events_pending ON events(next_attempt_at) WHERE state = 'pending';
CREATE INDEX events_occurred ON events(occurred_at);

CREATE TABLE garmin_credential_state (
    kind TEXT PRIMARY KEY NOT NULL CHECK (kind IN ('connect_session', 'personal_key')),
    episode INTEGER NOT NULL CHECK (episode >= 0),
    expired INTEGER NOT NULL CHECK (expired IN (0, 1)),
    fingerprint TEXT,
    changed_at TEXT NOT NULL
) STRICT;

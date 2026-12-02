-- migrations/0016_scheduler.sql tells manual full syncs from background ticks and keeps the
-- background scheduler's per-profile state. Existing runs were all started by hand. Resume and
-- Status read manual runs only; each trigger keeps its own newest runs. The state row holds
-- times, a mode and a short error code: never credentials, paths or Garmin response text.
ALTER TABLE sync_runs ADD COLUMN trigger TEXT NOT NULL DEFAULT 'manual'
    CHECK (trigger IN ('manual', 'scheduler'));
CREATE INDEX sync_runs_trigger ON sync_runs(trigger, id);

CREATE TABLE scheduler_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    last_tick_at TEXT,
    next_tick_at TEXT,
    mode TEXT NOT NULL,
    last_error TEXT CHECK (last_error IS NULL OR length(last_error) <= 64),
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
    last_coach_at TEXT,
    -- The local date whose workout_due_no_activity check already ran.
    due_checked_on TEXT
) STRICT;

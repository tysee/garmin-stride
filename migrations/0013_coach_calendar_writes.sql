-- migrations/0013_coach_calendar_writes.sql journals explicit placements of a library workout
-- on a Garmin calendar date and removals of one scheduled entry. A row is written before
-- Garmin is contacted; the same placement or removal stays unresolved at most once.
CREATE TABLE coach_calendar_writes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    action TEXT NOT NULL CHECK (action IN ('schedule', 'unschedule')),
    workout_id INTEGER NOT NULL CHECK (workout_id > 0),
    schedule_id INTEGER CHECK (schedule_id IS NULL OR schedule_id > 0),
    calendar_date TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'applied', 'not_applied', 'missing')),
    requested_at TEXT NOT NULL,
    mcp_request TEXT,
    CHECK (action = 'schedule' OR schedule_id IS NOT NULL)
) STRICT;
CREATE UNIQUE INDEX coach_calendar_pending_schedule ON coach_calendar_writes(workout_id, calendar_date)
    WHERE state = 'pending' AND action = 'schedule';
CREATE UNIQUE INDEX coach_calendar_pending_unschedule ON coach_calendar_writes(schedule_id)
    WHERE state = 'pending' AND action = 'unschedule';
CREATE INDEX coach_calendar_dates ON coach_calendar_writes(calendar_date);

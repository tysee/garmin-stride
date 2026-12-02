-- migrations/0014_activity_details.sql keeps per-activity physiology (heart rate, zones,
-- calories, Training Effect, load, linked workout ID) beside the summary list. A separate
-- table leaves existing activity rows valid; absent values stay null inside the document.
CREATE TABLE activity_details (
    garmin_id TEXT PRIMARY KEY NOT NULL REFERENCES activities(garmin_id),
    synced_at TEXT NOT NULL,
    document TEXT NOT NULL CHECK (json_valid(document))
) STRICT;

-- migrations/access/0003_background_sync.sql adds the per-user grant for scheduled Garmin
-- synchronization inside `serve --transport http`. Existing users stay manual-only; the local
-- administrator enables it explicitly, and `[scheduler] enabled` must also be true.
ALTER TABLE users ADD COLUMN background_sync INTEGER NOT NULL DEFAULT 0 CHECK(background_sync IN (0,1));

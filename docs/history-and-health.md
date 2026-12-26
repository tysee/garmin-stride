# Review activity, health and strength history

[Documentation](README.md) · [Project home](../README.md)

## Import a period, then read it locally

Complete [setup](getting-started.md) first. The examples assume `stride` is on PATH,
`GARMIN_STRIDE_CONFIG` points to your profile, and `.env` is your private Personal API
key file. Replace the example dates with your own period.

```sh
# Import everything for a period: activities, strength sets, health, Coach.
stride sync --start 2026-10-19 --end 2026-10-25
# After a failure or a stop, continue where it ended.
stride sync --resume

# Or import one dataset: the local activity cache only.
stride --env-file .env garmin sync --start 2026-10-19 --end 2026-10-25

# Search saved history without contacting Garmin.
stride activities search --start 2026-10-19 --end 2026-10-25 --limit 20
stride activities search --sport strength_training --limit 20
stride activities search --name "Morning" --limit 20
stride activities list --limit 20 --offset 20

# Read Garmin health and readiness; both Garmin credentials are required.
stride --env-file .env health sync --start 2026-10-19 --end 2026-10-25

# Inspect the imported days and a page of stored samples.
stride health list --start 2026-10-19 --end 2026-10-25
stride health show --date 2026-10-25
stride health samples --date 2026-10-25 --metric heart_rate --limit 100
stride --json health show --date 2026-10-25
```

Activity imports select Garmin local start dates; local activity searches use
inclusive UTC dates. Health dates use Garmin's calendar, with sleep assigned to
the wake-up day. Near midnight these scopes may differ.

Health imports cover at most 31 days per CLI call and commit each day atomically.
An activity period imports page by page. Completed pages and days survive a later
failure.

`stride sync` (menu: **Sync everything**) runs the steps in order over windows aligned
to the period start: activities in 31-day windows, strength sets in 31-day windows,
health one day at a time and Coach in 7-day windows, for up to 366 days. Activities
need the Personal API key; health and strength need the key and the Connect login;
Coach needs the login. A step whose credential is missing is skipped with the reason.
The first failed window ends its own step, and the later steps still run. Each window
is journaled in the profile database as it finishes, so the report says per step
whether it is complete, partial (with the failing window and cause), failed or
skipped, and the command exits non-zero unless every step is complete.
`stride sync --resume` continues the latest unfinished run and skips the windows it
already imported; a plain `stride sync` always fetches the whole period again, so
today's data is refreshed. Reads retry within the Garmin request bounds; writes
are never part of a sync. In the terminal, **Sync everything**, **Sync activities**
and **Health → Import health** offer date shortcuts and explicit confirmation;
viewing saved data never starts a sync.

## Activity details

Activity imports also store what Garmin reports with each activity: average and
maximum heart rate, time in heart-rate zones 1 to 5, calories, aerobic and anaerobic
Training Effect with its label, training load, and the Garmin workout the activity
was recorded from. A value Garmin did not report stays empty, never zero.

```sh
stride activities details 900000000001          # stored details, no Garmin request
stride garmin details 900000000001              # re-read them from Garmin (Connect session)
```

An assistant reads them with `get_activity_details_v1`. `details.status` is
`available`, `no_data` or `not_synced`. With the Garmin grant,
`sync_activity_details_v1` re-reads one stored activity's details, for example when the
zones are missing. When the activity came from a library workout, the reply names the
workout in full from the local library, even if the watch cut the name.

A pool swim (`lap_swimming`) also gets a `swimming` block, but only from a read by ID:
`stride garmin details ID` or `sync_activity_details_v1`. Activity imports do not carry it,
so it is null until that read, and it is always null for other sports. It holds the pool
length and, for the whole swim, for each interval and for each length:

| Field | Meaning |
| --- | --- |
| `distance_meters`, `strokes`, `stroke_type` | As Garmin recorded them; `mixed` when the parts differ |
| `moving_seconds` | Time spent swimming, without rest at the wall |
| `moving_pace_seconds_per_100m` | `moving_seconds` per 100 m of that distance |
| `rest_seconds` | Recorded time at the wall; an interval includes the rest that follows it |
| `swolf` | Garmin's value; if Garmin sends none for a length, its seconds plus its strokes |

Time while the watch timer was paused is not recorded and counts as neither. If Garmin
sends no average SWOLF, Stride averages the lengths, and only when every length has one.

To check which fields your account's Garmin responses carry before relying on them,
`stride garmin sample --kind activity --id ID` (or `activity-list`, `hr-zones`,
`exercise-sets`, `splits`, `weight --date DATE`) prints only the key and type tree of one
response. It prints no values and stores nothing, so the output is safe to share in
an issue.

## Understand freshness and missing data

- `not_synced`: no local import covers the requested day or evidence window.
- `no_data`: the import completed, but Garmin supplied no observations.
- An import timestamp says when Stride fetched data, not when it was measured.
- `refreshed_at` on a dataset means Stride read that dataset alone again after the
  day's import (`synced_at`). Background sync does this for the daily summary and
  weigh-ins during the day; the day's other datasets are as of `synced_at`.
- Readiness keeps each snapshot's time and context; an old score is not today's score.
- Body Battery is Garmin's energy estimate, not the watch battery level.

An empty sleep record with device flags or a sleep-need recommendation is still
missing observed sleep. Body Battery timestamp placeholders with null values are
not measured samples. Missing values are never replaced with zero.

## Review actual strength sets

```sh
stride --env-file .env benchmark sync --start 2026-10-01 --end 2026-10-25
stride benchmark sync-activity --id 501
stride benchmark list
stride benchmark context --key BARBELL_BENCH_PRESS --start 2026-10-01 --end 2026-10-25
```

Open **Activities**, choose a stored strength activity, and inspect its sets or
import them from Garmin. `benchmark sync-activity --id ID` (menu: **Import sets from
Garmin**) reads only that activity's sets with the Connect session: no Personal API
token, activity search or benchmark catalogue. It does not mark the date as covered
for other activities. Each set and rest carries its UTC start time and duration when
Garmin recorded them. Sessions imported before Stride read set timing report
`timing: not_synced`; import that activity's sets again to fill it.
An assistant uses `get_activity_sets_v1` with that activity's Garmin ID, and with the
Garmin grant can import them with `sync_activity_sets_v1`. Sets are
available only after a strength import covered its UTC date or imported that activity. Category-only records
remain visible but cannot establish an exact exercise's benchmark.

See [benchmark proposals](workouts.md#benchmark-exercises) for the separate
review-and-save workflow.

## Ask your assistant

> Compare my activities, sleep and morning readiness for October 19–25. State the
> dates of the observations and flag missing data. Read local data only.

If newer data is needed, explicitly request an import. Agent imports require the
[Garmin access grant](assistant.md#garmin-writes-from-your-assistant).

## Supported data

| Data | Fields | Source |
| --- | --- | --- |
| Activities | ID, name, sport, start time, duration, distance | Personal API |
| Activity details | Heart rate, zone times, calories, Training Effect, training load, linked workout | Personal API or Connect session |
| Daily summary | Steps, floors, calories, intensity minutes, stress, hydration, respiration | Personal API |
| Heart rate | Resting, minimum, maximum, samples | Personal API |
| Sleep | Duration, stages, awakenings, score, quality, start and end, `confirmation` (`tentative` while Garmin may still change the window, `final`) | Personal API |
| HRV | Overnight summary, baseline, status, samples | Personal API |
| Body Battery | Summary, charge and drain, interval minimum/maximum samples | Personal API |
| SpO₂ | Summary and samples | Personal API |
| Weight | Weight and BMI; body fat, body water, bone and muscle mass, visceral fat, physique rating, metabolic age and source when the scale measures them | Personal API |
| Training readiness | Every snapshot with timestamp, context and factors | Connect session |

What you get depends on your device and account. A manual weigh-in has weight and
BMI only; composition comes from a scale that measures it, and each weigh-in keeps
only the fields it reported. Missing data is reported as missing, never as zero. Body Battery is Garmin's energy estimate, not the watch
battery.

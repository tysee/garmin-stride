# Review and adjust a Garmin Coach week

[Documentation](README.md) · [Project home](../README.md)

## Inspect a week

Requires a saved Connect session (`stride garmin login`). Replace these example
dates with a window of at most seven days. Sync reads Garmin and updates the local
cache; it does not edit the remote plan.

```sh
stride coach sync --start 2026-10-26 --end 2026-11-01
stride coach show --start 2026-10-26 --end 2026-11-01
stride --json coach show --start 2026-10-26 --end 2026-11-01
```

`show` reads the exact imported window. It does not fetch missing dates or combine
different cached windows. In the terminal, open **Coach**, select a session, then
open **Workout steps** or the linked activity when available locally.

## Propose adjustments from results

1. Import the Coach week and the strength evidence period. For example:
   `stride --env-file .env benchmark sync --start 2026-10-01 --end 2026-10-25`.
   Health imports are optional context; missing observations must stay explicit.
2. Ask your connected assistant to read the plan, exact exercise sets and benchmark
   context. Have it propose local changes with reasons and uncertainty.
3. Open **Coach → Review drafts** or run `stride workout drafts` and
   `stride workout review --id DRAFT_ID`. Review the source plan, affected workout
   IDs/dates, sets, repetitions, loads and before/after definitions.
4. Stop here if you only wanted a proposal. Nothing has been saved in Garmin.

Example prompt:

> Read my Push, Pull, Legs Coach plan for October 26–November 1 and my recorded
> strength results. Propose workout and load changes as local drafts. Show
> before → after, explain the evidence and missing data, and do not save to Garmin.

The assistant should not treat `light`, `moderate` or `heavy` as fixed kilograms,
invent loads from missing sets, or treat a category-only set as an exact exercise.
Changing a workout's recommended load and updating its stored 1RM benchmark are
separate operations.

## Approve a specific revision and verify it

After review, a separate command such as “Save draft 12 revision 2 to Garmin”
authorizes the granted assistant to save that revision. The equivalent CLI action
is `stride workout save --id DRAFT_ID --revision REVISION`; it **writes to Garmin**
immediately and does not open an additional confirmation prompt.

Stride checks the source, journals the write and reads Garmin back. Inspect the draft
again and require `verified`; then re-run `coach sync` for the same week and check
the plan and schedule links. A timeout is not permission to retry: follow the
[pending-save procedure](workouts.md#command-reference).

## Move one session to another date

Garmin allows rescheduling for Strength Coach and Expert Running plans; the adaptive
Run, Cycling, Triathlon and Fitness Coach plans refuse it by design, and Garmin
decides how far a session may move. Stride only forwards your request and reports the
answer. The session must be in an imported local window; `coach show` prints each
session's schedule ID.

```sh
stride coach reschedule --schedule-id SCHEDULE_ID --date 2026-11-02
stride coach show --start 2026-10-26 --end 2026-11-01
stride coach sync --start 2026-10-26 --end 2026-11-01
stride coach sync --start 2026-11-02 --end 2026-11-08
```

The move is journaled before Garmin is contacted, then Stride reads the calendar entry,
refuses to continue if its date or workout differs from the local snapshot, sends the
new date and reads the entry back. The journal row ends as `moved`, `not_applied`
(Garmin refused with HTTP 4xx) or `missing` (Garmin no longer returns the entry). An
unknown outcome stays `moving`: run `stride coach reconcile-reschedule --schedule-id ID`,
which only reads Garmin, or `stride coach clear-reschedule --schedule-id ID` after you
checked the calendar yourself. Nothing is retried automatically.

Local snapshots are not rewritten by a move. Sync the week the session left and the
week it joined before trusting either window again; `coach show` and `get_coach_v1`
list the journal rows touching a window beside its snapshot. In the terminal, open the
session and choose **Reschedule**; the review shows the plan, workout, schedule ID and
both dates before the confirmation.

Over MCP the granted assistant may call `reschedule_coach_session_v1` and
`reconcile_coach_reschedule_v1` with your quoted instruction, after you asked for that
exact move in the conversation. Closing an unresolved move stays a CLI/menu action.

## Place a library workout on a date or remove a session

A move only works for a session that is already on the calendar. To lay out weeks a
plan has not filled yet, or to add standalone cardio days, place a library workout on
a date; to drop a session, remove its calendar entry.

```sh
stride workout list --standalone        # or coach show: the workout ID column
stride coach schedule --workout-id WORKOUT_ID --date 2026-11-04
stride coach unschedule --schedule-id SCHEDULE_ID
stride coach show --start 2026-11-02 --end 2026-11-08
stride coach sync --start 2026-11-02 --end 2026-11-08
```

The two commands take different IDs. `schedule` takes a library **workout ID** (a
standalone workout or one belonging to a plan; it must be in the local library) and
creates a new calendar entry; Garmin answers with its new schedule ID. `unschedule`
takes the **schedule ID** of one session in an imported week (`coach show`) and removes
only that calendar entry; the workout stays in the library. Passing a schedule ID to
`schedule`, or a workout ID to `unschedule`, is refused before Garmin is contacted.

Both are journaled before Garmin is contacted and sent once. `schedule` posts the date
for the workout, then reads the new entry back. `unschedule` re-reads the entry, refuses
to continue if its date or workout differs from the local snapshot (sync that week and
decide again), deletes it and reads it back. The journal row ends as `applied`,
`not_applied` (Garmin refused with HTTP 4xx, does not know the workout, or the entry
changed) or `missing` (the entry was already gone, or Garmin does not return a placement
it acknowledged). An unknown outcome stays `pending` and blocks the same placement or
removal: run `stride coach reconcile-calendar-write --id WRITE_ID`, which only reads
Garmin, or `stride coach clear-calendar-write --id WRITE_ID` after you checked the
calendar yourself. A placement whose answer never arrived has no schedule ID to read
back, so only clearing closes it. A pending removal also blocks moving that session.
Nothing is retried automatically, and several dates are several separate requests.

Local snapshots are not rewritten: sync the affected week before trusting it again.
`coach show` and `get_coach_v1` list the journaled placements and removals dated in a
window (`calendar_writes`) beside its snapshot. In the terminal, **Coach → Schedule
workout** places a workout after a review of the workout, plan and date; a session's
**Unschedule** removes it after the same kind of review; **Calendar writes** lists the
week's journal and settles an unresolved row.

Over MCP the granted assistant may call `schedule_workout_v1` and
`unschedule_workout_v1` with your quoted instruction, after you asked for that exact
workout and date, or that exact session, in the conversation. Reconciling and closing
an unresolved placement or removal stays a CLI/menu action.

## Supported behavior and limits

The terminal Training section separates **Workouts** (standalone library entries)
from **Coach** (plans and sessions by calendar week). Coach opens the current UTC
week locally, labels unsynced windows, and lets you choose another Garmin calendar
week, move backward/forward, explicitly sync, inspect plan details and workout
steps, and open the shared draft review queue. Opening or navigating never contacts
Garmin. `stride workout list --standalone` uses the same library filter.

Coach is Garmin's calendar and workout interface; the connected model proposes
changes through Stride. `stride coach sync --start DATE --end DATE` explicitly reads
active plans and scheduled workouts for at most seven Garmin calendar days. The
snapshot and editable workouts commit together; a failed import preserves the
previous snapshot. The snapshot's `plans` holds every plan active in the window plus
any plan a session of the window still references, so a session moved past its plan's
end date keeps its plan even though the plan's dates no longer overlap the window. A
session whose plan Garmin no longer returns at all is left out of the snapshot and
reported in `skipped_sessions` (schedule ID, date, workout ID, plan ID); the rest of
the week is imported normally. `stride coach show --start DATE --end DATE` reads that exact local
window, including plan IDs, schedule IDs and associated activity IDs. An absent
activity link is not proof that a workout was not performed.

MCP exposes `sync_coach_v1` (explicit granted import) and `get_coach_v1` (local
snapshot). The agent reads the current plan, stored activity sets and benchmark
context, then creates a source-linked workout draft with an `explanation` describing
the evidence, recommended loads, uncertainty and changes. Review returns BEFORE
and AFTER definitions. Saving is a separate explicit user instruction using the
existing revision-checked, journaled save tool, followed by Garmin read-back.
Coach load labels (`light`, `moderate`, `heavy`) and minimum repetitions round-trip;
absolute kilograms, benchmark percentages and relative load labels are exclusive.
Changing a relative label to kilograms must be an explicit proposal, never an
inferred conversion. The source plan ID is retained and checked on read-back.

Stride edits one scheduled workout definition at a time, and moves, places or removes
one calendar entry at a time; it does not change Coach preferences, shift the rest of a plan or replace
Garmin's adaptive algorithm. Repeated
sessions referencing the same workout ID share that definition. The agent must
show the affected IDs/dates before saving. Refresh the Coach snapshot after a save
to check the calendar linkage. Garmin can subsequently change adaptive workouts;
Stride never adjusts anything in the background or claims a permanent override.
